use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, AnyView, AnyWindowHandle, App, Bounds, ClipboardItem, Context, CursorStyle,
    DispatchPhase, Entity, ExternalPaths, FocusHandle, FontWeight, KeyDownEvent,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, ScrollDelta, ScrollWheelEvent, Size, StyleRefinement, Subscription, Task, WeakEntity,
    Window, WindowHandle, canvas, div, prelude::*, px, rgb, rgba,
};
use owo_mux_core::{
    ActiveAssetSelections, ActiveRepoResolution, AddonLifecycleAction, AgentRegistry,
    AgySessionContext, AmbientPreset, AmbientSliverState, AppSettings, ArtifactError,
    ArtifactResolver, ArtifactStateSnapshot, ArtifactTarget, AssetRegistry, AttentionColorUpdate,
    BridgesConfig,
    BuddyIconId, BuddySpriteCommand, ClickCursorTrigger, CockpitController, CockpitRuntime,
    CockpitStateSnapshot, ContextDrawerWasmPluginSummary, ContextPluginId, ControlCommand,
    ControlError, CoreError, CustomAmbientSpec,
    CustomBuddyCharacter, CycleDirection, DEFAULT_AGENT_FALLBACK, DEFAULT_MOUSE_SCROLL_MULTIPLIER,
    DEFAULT_SPEAK_LIST_LIMIT, DEFAULT_TERMINAL_FONT_SIZE_PX, DEFAULT_TOAST_AUTO_DISMISS_SECS,
    DefaultSidebarMode, DetectedAgentKind, DiscoveredArtifact, DiscoveredArtifactTarget,
    DispatchLauncherSnapshot, DispatchPlan, DispatchRequest, EasterEggClickOutcome,
    EasterEggClickTracker, FocusTarget, GhosttyImportReport, Host, HostConnectionStatus, HostId,
    HostKind, IconPackId, JsonValue, KeepAliveController, KeyModifiers, LayoutPreset,
    LocalBuddyPack, MAX_CONTROL_STATE_DISCOVERED_ARTIFACTS,
    MAX_TERMINAL_SNAPSHOT_LINES_PER_SESSION, MAX_TERMINAL_SNAPSHOT_TOTAL_ITEMS, McpConfig,
    McpPolicy, NotificationSettingsUpdate, OwOAddonId, OwoMuxConfig, PaletteActionKind,
    PaletteArtifactAction, PaletteCategory, PaletteItem, PaletteItemKind, PaletteKeyAction,
    PalettePrefixFilter, PanelSlot, PersistedSession, PersistedSessionsState, PowerAssertion,
    PumpOutcome, RegisteredWasmPanel, RemoteHostConfig, RepoSlug, ResolvedArtifact, RightDrawerTab,
    SPEAK_BG_PROBE_INTERVAL_MS, STATUS_BAR_USAGE_REFRESH_INTERVAL_MS,
    SYSTEM_MONITOR_POLL_INTERVAL_MS, ScreenshotWindow, SessionBackend, SessionHistory,
    SessionHistoryEntry, SessionHistoryError, SessionId, SessionStatus,
    SessionTerminalTextSnapshot, SessionTrackerAction, SessionTrackerItem, SettingsStateSnapshot,
    SettingsTab, SidebarMode, SmartCopyTarget, SpeakBridgeError, SpeakBridgePort,
    SpeakRefreshDecision, SpeakStoreFingerprint, SpeakTabMode, StatusBarInput,
    StatusBarSettingsUpdate, TERMINAL_FONT_SIZE_STEP_PX,
    TICKET_SYNC_STALE_THRESHOLD_MS, TerminalBackend, TerminalBridgeConfig, TerminalCursor,
    TerminalKeyInput, TerminalLinkSpan, TerminalMouseAction, TerminalMouseButton,
    TerminalMouseEvent, TerminalScroll, TerminalSettings, TerminalSettingsUpdate, TerminalSize,
    TerminalSnapshot, ThemeColors,
    ThemeOverrides, ThemePreset, TicketFilter, TicketId, TicketRecord, TicketSyncPhase,
    TicketsConfig, TicketsStateSnapshot, TmuxPaneInfo, ToastActionButton, ToastCenter,
    ToastClickOutcome, ToastId, ToastKind, ToastPushOutcome, ToastRequest, UiHeartbeat,
    UiNavigationTarget, UiStateSnapshot, UnattachedPaneItem, UnixSpeakBridgeClient,
    UsageCacheState, WindowsStateSnapshot, add_remote_host_to_config_path_with_legacy,
    apply_buddy_note_command, apply_buddy_sprite_command, apply_layout_to_runtime,
    apply_restored_session_metadata, artifact_kind_wire_name, build_attach_pane_palette_item,
    build_reopen_session_palette_item, build_terminal_text_palette_items,
    build_ticket_dispatch_prompt, capture_closed_session_history_entry,
    capture_persisted_sessions_preserving_order, clamp_mouse_scroll_multiplier,
    clamp_terminal_font_size_px, clamp_terminal_padding_px, clear_dismissed_remote_pane,
    current_epoch_ms, decode_working_directory_path, default_ambient_state_path,
    default_assets_dir, default_ghostty_config_paths, default_session_history_path,
    default_sessions_state_path, default_settings_path, detect_owo_control_installed,
    detect_owo_speak_installed,
    encode_primary_screen_cmd_shortcut, evaluate_speak_refresh_tick, execute_get_session_status, execute_list_sessions, execute_read_terminal, execute_send_keys,
    expand_tilde_path, extract_logical_line_at, extract_word_at, file_url_to_html_path,
    format_dropped_paths, format_shell_path, group_tickets, handle_removed_keep_alive_popover,
    is_safe_openable_url, is_ticket_sync_stale, is_valid_agent_command,
    load_ambient_state, load_app_settings_or_default, load_ghostty_config_file,
    load_session_history, load_sessions_state, match_configured_repo_for_dir,
    merge_repo_ticket_records, normalize_html_artifact_path, parse_local_pack_character_id,
    persisted_adoption_target_index, plan_worktree_dispatch_with_registry,
    probe_speak_store_fingerprint, project_status_bar_with_context, record_dismissed_remote_pane,
    remove_remote_host_from_config_path, remove_remote_host_from_config_path_with_legacy,
    resolve_active_context_plugin, resolve_active_session_repo, resolve_addon_lifecycle_command,
    resolve_and_parse_ghostty_import,
    resolve_relative_artifact_path, resolve_restored_working_directory, resolve_cmd_hover_link,
    resolve_session_tracker_action, resolve_smart_copy_target, resolve_speak_tab_enabled,
    resolve_target_session_id, sanitize_speak_terminal_insert_text, serialize_ambient_state, serialize_ambients_list_payload,
    serialize_app_settings, serialize_attention_result, serialize_buddy_sprites_list_payload,
    serialize_close_result, serialize_cockpit_state, serialize_cycle_result,
    serialize_dismiss_toasts_payload, serialize_dispatch_launcher_payload,
    serialize_dispatch_result, serialize_ghostty_import_payload, serialize_keep_alive_payload,
    serialize_layout_payload, serialize_navigate_ui_payload, serialize_palettes_list_payload,
    serialize_panels_payload, serialize_send_toast_payload, serialize_session_history,
    serialize_sessions_state, serialize_settings_state_payload, serialize_terminal_themes_payload,
    serialize_tickets_payload, serialize_tickets_state_payload,
    session_id_to_json, should_auto_adopt_discovered_remote_pane,
    should_auto_refresh_visible_tickets, should_probe_speak_bridge, speak_next_deadline_ms,
    step_toast_auto_dismiss_secs, tickets_next_deadline_ms, validate_font_family,
};

use crate::app_adapters::{
    AppBellPlayer, AppPowerAssertion, AppSessionBackend, AppTerminalBackend,
};
use crate::buddy_sprites::{decode_pack_strip_png, decode_rgba_png};
use crate::control_socket::{self, PtyPidProvider, UnixControlListener};
use crate::file_drop::{format_staging_status_banner, next_drop_id, stage_dropped_paths_to_remote};
use crate::artifact_snapshot::{
    ArtifactSnapshotCache, ArtifactSnapshotCacheKey, CapturedArtifactSnapshot,
    OffscreenArtifactSnapshotter,
};
use crate::file_index::{
    FileCacheStatus, FileIndexCache, FileIndexTarget, RemoteFileIndexTarget, WorkspaceFileIndex,
    index_workspace_target, join_workspace_path,
};
use crate::gh_tickets::{GhTicketSource, load_tickets_config};
use crate::local_pty::LocalPtySessionBackend;
use crate::macos_capture;
use crate::macos_power::{MacOsPowerEnvironmentObserver, probe_macos_power_environment};
use crate::macos_qos::{ThreadQosClass, spawn_future_on_qos_queue, spawn_on_qos_queue};
use crate::macos_window;
#[cfg(any(test, feature = "sim-harness"))]
use owo_mux_core::{SpeakSnippet, SpeakStatus, SpeakTranscriptSummary};
#[cfg(any(test, feature = "sim-harness"))]
use crate::panels::ArtifactPreviewStatus;
use crate::panels::{
    AddonLifecycleState, AmbientSliverHost, ArtifactHoverPreviewState, ArtifactListProps,
    ArtifactPanelHost, ArtifactPreviewKey, ArtifactPreviewProps, BuddiesSliverState, BuddyCharacterPickerState, BuddyCharacterPickerViewport,
    CommandPaletteState, DEFAULT_NEW_FOLDER_NAME, HoverLeaveOutcome, MonitorHostPill,
    PREVIEW_HOVER_DEBOUNCE_MS, PREVIEW_HOVER_LEAVE_GRACE_MS, RightDrawerProps,
    RunbookPopoverViewport, STATUS_BAR_HEIGHT_PX, SessionDragReorderState,
    SessionTrackerState, SidebarContextMenuTarget, SidebarDragSource, SidebarDropTarget,
    SidebarItemSpan, SpeakFilterTab, SystemMonitorRenderProps, SystemMonitorState,
    TicketDetailModalState, TicketsPanelState, TranscriptsPanelState, ZoomModalState,
    ZoomModalViewport,
    active_builtin_icon_for_session, apply_buddy_picker_sprite, compute_artifact_preview_layout,
    detect_completed_tickets, detect_installed_agents, drop_slot_to_target_index,
    error_should_offer_configure_hosts, render_ambient_sliver, render_ambient_style_popover_overlay,
    render_buddy_character_picker, render_command_palette, render_right_drawer,
    render_runbook_step_popover, render_session_tracker,
    render_sidebar_panel, render_status_bar, render_system_monitor_modal,
    render_ticket_detail_modal, render_tickets_kanban_modal, render_toast_overlay,
    sanitize_lifecycle_error_output, select_buddy_picker_custom_tab,
    select_buddy_picker_local_pack, select_buddy_picker_pack,
    toggle_buddy_character_picker_with_local_pack,
};
use crate::persistence_worker::PersistenceWorker;
use crate::remote_artifact::{
    FetchedRemoteArtifact, RemoteArtifactCache, RemoteArtifactError, RemoteArtifactExistence,
    RemoteArtifactFetchTracker, RemoteArtifactRequest, build_remote_artifact_fetch_command,
    fetch_remote_artifact, lookup_cached_remote_artifact, probe_remote_artifacts_existence,
    resolve_remote_artifact_request,
};
use crate::remote_tmux::{
    DiscoveredRemotePane, LocalSessionBackend, MultiHostSessionBackend, RemoteConnectionStatus,
    RemoteTmuxSessionBackend, upsert_discovered_pane,
};
use crate::settings_window::{
    self, SettingsAddonSnapshot, SettingsHostRow, SettingsSnapshot, SettingsWindow,
    apply_startup_app_settings,
};
use crate::sidebar_rename::{InlineSidebarRename, InlineSidebarRenameOutcome, SidebarRenameTarget};
#[cfg(any(test, feature = "sim-harness"))]
use crate::sim_fixture::{BuiltSimRuntime, SimFixture, SimTempArtifactDir};
use crate::system_metrics::{
    MetricsHostTarget, collect_metrics_for_host_with_override, collect_status_bar_metrics_for_host,
    collect_usage_and_agy_context_for_host_with_override, current_epoch_secs,
    invalidate_all_agy_usage_caches, local_usage_cache_file_present,
    read_local_agy_session_context,
};
use crate::terminal_bridge::TerminalBridgeController;
use crate::terminal_canvas::{
    ShapedRowCache, TerminalContextMenuState, TerminalRenderConfig, TerminalSelectionState,
    clamp_menu_origin, compute_terminal_size_from_pixels_with_padding,
    estimate_terminal_context_menu_height, measure_cell_width_with_config, paint_terminal_snapshot,
    resolve_cmd_shift_c_copy_text, resolve_selected_copy_text,
};
use crate::theme::{
    ResizeDividerMouseDownOutcome, RightPanelResizeState, SIDEBAR_CONTEXT_MENU_WIDTH_PX,
    TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX, sidebar_width_px,
};
use crate::wakeup::{WakeupSignal, wakeup_channel};
use crate::worktree_dispatch::{
    DispatchSpawnCommand, build_agent_spawn_command, build_dispatch_spawn_command,
    discover_git_repo_from_dir, discover_remote_git_repo_from_dir, prepare_worktree_for_host,
};
use crate::{
    LaunchOptions, ResetLayout, ToggleCommandPalette, ToggleSystemMonitor, ToggleTicketsKanban,
};

/// Maximum idle sleep between `UiHeartbeat` refreshes (0.5 Hz, well inside `health`'s 5 s stall threshold).
const UI_HEARTBEAT_IDLE_INTERVAL_MS: u64 = 2_000;
/// Fallback poll interval in milliseconds used only if macOS event-driven power/display notification registration fails (`PROG-051`).
const POWER_ENV_FALLBACK_POLL_INTERVAL_MS: u64 = 5_000;
/// Minimum non-zero sleep duration in milliseconds when scheduling the deadline timer task.
const MIN_DEADLINE_SLEEP_MS: u64 = 1;
/// Coalescing yield interval (~30 Hz) between occluded/background PTY burst drains so AppKit and `control.sock` stay responsive.
const OCCLUDED_BURST_COALESCE_INTERVAL: Duration = Duration::from_millis(33);
/// Maximum age of an armed `on_next_frame` drain before treating `CVDisplayLink` as paused (occluded/lid-closed/headless).
const FRAME_DRAIN_STALE_TIMEOUT: Duration = Duration::from_millis(25);
/// Initial terminal grid columns before the first GPUI layout measurement arrives.
const INITIAL_TERMINAL_COLS: u16 = 100;
/// Initial terminal grid rows before the first GPUI layout measurement arrives.
const INITIAL_TERMINAL_ROWS: u16 = 32;
/// Initial fallback cell width in pixels before CoreText measures the font.
const INITIAL_CELL_WIDTH_PX: u32 = 8;
/// Initial fallback cell height in pixels before CoreText measures the font.
const INITIAL_CELL_HEIGHT_PX: u32 = 19;
/// Half-period in milliseconds for optional terminal cursor blinking (~530 ms standard macOS caret cadence).
const CURSOR_BLINK_HALF_PERIOD_MS: u64 = 530;
/// Maximum logical width in pixels for the floating bottom-left `Cmd`-hovered URL preview chip.
const TERMINAL_LINK_PREVIEW_MAX_WIDTH_PX: f32 = 520.0;
/// Maximum lines scrolled per wheel event to keep viewport updates bounded and overflow-safe.
const MAX_SCROLL_LINES_PER_EVENT: isize = 200;
/// Maximum mouse wheel button reports (`64`/`65`) sent per wheel event to prevent PTY flooding during fast trackpad flicks.
const MAX_MOUSE_WHEEL_STEPS_PER_EVENT: usize = 20;
/// Starting counter for numbered Session labels spawned after the initial Session.
const INITIAL_SESSION_LABEL_NUMBER: u64 = 2;
/// Semi-transparent dark scrim behind the centered Session close confirmation modal (`~47%` alpha black, matching the Command Palette backdrop).
const CLOSE_CONFIRM_BACKDROP_RGBA: u32 = 0x0000_0078;
/// Maximum logical width in pixels of the centered Session close confirmation card (400 px comfortably fits a Session title, Host badge, and two action buttons on one row).
const CLOSE_CONFIRM_MAX_WIDTH_PX: f32 = 400.0;
/// Minimum horizontal viewport margin in logical pixels preserved on each side of the close confirmation card (24 px matches standard modal edge breathing room).
const CLOSE_CONFIRM_EDGE_MARGIN_PX: f32 = 24.0;
/// Floor width in logical pixels for the close confirmation card on narrow windows (240 px keeps the headline and wrapped footer controls readable without clipping).
const CLOSE_CONFIRM_MIN_WIDTH_PX: f32 = 240.0;
/// Starting monotonic sequence counter used to generate collision-free remote file-drop directory IDs.
const INITIAL_FILE_DROP_SEQUENCE: u64 = 1;
/// Background polling interval for checking local HTML / Rust → WASM hot-reload changes off the UI thread.
const ARTIFACT_HOT_RELOAD_INTERVAL: Duration = Duration::from_millis(350);
/// Maximum wait for the GPUI main thread to execute a queued control command before returning a timeout error.
const CONTROL_COMMAND_REPLY_TIMEOUT: Duration = Duration::from_secs(25);
/// Debounce window in milliseconds before flushing working-directory-only changes to `sessions.json`.
const SESSIONS_CWD_SAVE_DEBOUNCE_MS: u64 = 1_000;
/// Brief delay after replying to `quit` so the control socket flushes the JSON response before `[NSApp terminate:]` runs (`PROG-051`).
const CONTROL_QUIT_FLUSH_DELAY: Duration = Duration::from_millis(50);
/// Brief delay after opening Settings on demand during `capture_screenshot --open` so AppKit realizes its backing layer (`PROG-051`).
const SETTINGS_CAPTURE_READY_DELAY: Duration = Duration::from_millis(50);
/// Brief delay between bracketed paste and Enter (`\r`) during coordinated Ticket Dispatch so TUI harnesses flush paste buffers before submitting (`PROG-051`).
#[expect(
    dead_code,
    reason = "Retained intact while Tickets UI Dispatch buttons are removed (#174)"
)]
const COORDINATED_DISPATCH_SUBMIT_DELAY: Duration = Duration::from_millis(50);
/// Extra top inset in logical pixels above the terminal surface while the 56 px ambient bar is visible so row 0 stays crisp beneath the downward drop shadow.
const AMBIENT_TERMINAL_TOP_INSET_PX: f32 = 4.0;
/// Default logical X coordinate used to anchor the runbook step-progress popover when opened programmatically via `ctl ui runbook-popover` (`PROG-051`).
const DEFAULT_RUNBOOK_POPOVER_ANCHOR_X_PX: f32 = 960.0;
/// Default logical Y coordinate used to anchor the runbook step-progress popover when opened programmatically via `ctl ui runbook-popover` (`PROG-051`).
const DEFAULT_RUNBOOK_POPOVER_ANCHOR_Y_PX: f32 = 220.0;

/// Active `CockpitRuntime` parameterized by zero-cost compile-time adapter enums (`PROG-045`).
type AppRuntime = CockpitRuntime<AppSessionBackend, AppTerminalBackend>;

/// Queued `control.sock` request sent from the socket listener thread to the GPUI main thread.
struct PendingControlRequest {
    /// Validated, capability-authorized control command to execute on `CockpitShell`.
    command: ControlCommand,
    /// One-shot synchronous channel carrying the JSON result or error back to the socket handler.
    reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
    /// Shared cancellation flag set by the socket thread if `CONTROL_COMMAND_REPLY_TIMEOUT` expires before execution.
    timed_out: Arc<AtomicBool>,
}

/// Cached per-Host agent usage TSV reading, poll throttle timestamp, and staleness tracking powering the Bottom Status Bar.
struct CachedHostUsage {
    /// Latest parsed usage cache state for this Host (retained across transient SSH errors).
    state: UsageCacheState,
    /// Host wall-clock Unix epoch seconds observed when `state` was last collected.
    collected_at_epoch_secs: i64,
    /// Monotonic local instant when `state` was last fetched so elapsed age advances without local/remote clock skew.
    fetched_at: Instant,
    /// Monotonic local instant of the most recent poll attempt (success or failure) enforcing the 10 s minimum cadence.
    last_attempt_at: Instant,
    /// Whether the most recently rendered/notified state for this Host was stale (`> 5m`).
    last_notified_stale: bool,
    /// Last logged probe error string for this Host so persistent SSH outages log once instead of every 10 s.
    last_error: Option<String>,
}

impl CachedHostUsage {
    /// Returns whether `state` is stale (`> 5m`) at `epoch_secs`.
    const fn is_state_stale(state: &UsageCacheState, epoch_secs: i64) -> bool {
        match state {
            UsageCacheState::Available(usage) => usage.is_stale(epoch_secs),
            UsageCacheState::Missing | UsageCacheState::Unreadable => false,
        }
    }

    /// Creates a fresh cache entry from a successful usage collection at `now`.
    fn from_collected(state: UsageCacheState, collected_at_epoch_secs: i64, now: Instant) -> Self {
        let last_notified_stale = Self::is_state_stale(&state, collected_at_epoch_secs);
        Self {
            state,
            collected_at_epoch_secs,
            fetched_at: now,
            last_attempt_at: now,
            last_notified_stale,
            last_error: None,
        }
    }

    /// Estimates the Host's current wall-clock Unix epoch seconds at `now` by advancing `collected_at_epoch_secs` monotonically.
    fn estimated_now_epoch_secs_at(&self, now: Instant) -> i64 {
        let elapsed_secs = i64::try_from(now.saturating_duration_since(self.fetched_at).as_secs())
            .unwrap_or(i64::MAX);
        self.collected_at_epoch_secs.saturating_add(elapsed_secs)
    }

    /// Estimates the Host's current wall-clock Unix epoch seconds at `Instant::now()`.
    fn estimated_now_epoch_secs(&self) -> i64 {
        self.estimated_now_epoch_secs_at(Instant::now())
    }

    /// Returns the remaining delay before `interval` has elapsed since `last_attempt_at`.
    fn remaining_throttle_delay(&self, interval: Duration, now: Instant) -> Option<Duration> {
        interval.checked_sub(now.saturating_duration_since(self.last_attempt_at))
    }

    /// Records a successful usage poll into `cache` for `host_id`, returning `true` when the rendered bar changed (`RULE-027`).
    fn record_success(
        cache: &mut BTreeMap<HostId, Self>,
        host_id: HostId,
        next_state: UsageCacheState,
        next_epoch_secs: i64,
        now: Instant,
    ) -> bool {
        let next_stale = Self::is_state_stale(&next_state, next_epoch_secs);
        let changed = match cache.get(&host_id) {
            None => true,
            Some(existing) => {
                existing.state != next_state || existing.last_notified_stale != next_stale
            }
        };
        cache.insert(
            host_id,
            Self {
                state: next_state,
                collected_at_epoch_secs: next_epoch_secs,
                fetched_at: now,
                last_attempt_at: now,
                last_notified_stale: next_stale,
                last_error: None,
            },
        );
        changed
    }

    /// Records a failed usage poll into `cache` for `host_id` (`RULE-025`), preserving any prior snapshot,
    /// enforcing the 10 s throttle floor, and returning `(should_notify, Option<new_error_to_log>)`.
    fn record_failure(
        cache: &mut BTreeMap<HostId, Self>,
        host_id: HostId,
        error: String,
        fallback_epoch_secs: i64,
        now: Instant,
    ) -> (bool, Option<String>) {
        match cache.get_mut(&host_id) {
            Some(existing) => {
                existing.last_attempt_at = now;
                let log_error = if existing.last_error.as_deref() != Some(error.as_str()) {
                    existing.last_error = Some(error.clone());
                    Some(error)
                } else {
                    None
                };
                let estimated_now = existing.estimated_now_epoch_secs_at(now);
                let now_stale = Self::is_state_stale(&existing.state, estimated_now);
                let changed = existing.last_notified_stale != now_stale;
                if changed {
                    existing.last_notified_stale = now_stale;
                }
                (changed, log_error)
            }
            None => {
                cache.insert(
                    host_id,
                    Self {
                        state: UsageCacheState::Missing,
                        collected_at_epoch_secs: fallback_epoch_secs,
                        fetched_at: now,
                        last_attempt_at: now,
                        last_notified_stale: false,
                        last_error: Some(error.clone()),
                    },
                );
                (false, Some(error))
            }
        }
    }
}

/// Bitmask targeting independent `AnyView::cached` panel entities for isolated GPUI repaints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct PanelDirtyMask(u8);

impl PanelDirtyMask {
    /// No panel or shell chrome repaint required.
    const NONE: Self = Self(0);
    /// Invalidates the cached Left Sidebar Panel (`SidebarPanelView`).
    const SIDEBAR: Self = Self(1 << 0);
    /// Invalidates the cached Center Terminal Panel (`TerminalPanelView`).
    const TERMINAL: Self = Self(1 << 1);
    /// Invalidates the cached top Ambient Sliver (`AmbientPanelView`).
    const AMBIENT: Self = Self(1 << 2);
    /// Invalidates the cached Unified Right Drawer (`RightDrawerPanelView`).
    const RIGHT_DRAWER: Self = Self(1 << 3);
    /// Invalidates the cached Bottom Status Bar (`StatusBarPanelView`).
    const STATUS_BAR: Self = Self(1 << 4);
    /// Invalidates top-level `CockpitShell` overlays (toasts, modals, popovers) without fanning out to clean sibling panels.
    const SHELL_CHROME: Self = Self(1 << 5);

    /// Returns `true` when no bits are set.
    const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` when every bit in `other` is set in `self`.
    const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns the bitwise union of `self` and `other`.
    const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Pure dirty-routing inputs describing what changed during a hot-path tick or wakeup (`RULE-024`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct FrameDirtyInputs {
    /// Active Session terminal viewport received output, exited, errored, or switched.
    active_terminal_dirty: bool,
    /// Any Session's sidebar/drawer/status chrome (status, title, CWD, telemetry, attention) changed.
    chrome_dirty: bool,
    /// Active Session repository discovery updated the Tickets panel.
    repo_sync_changed: bool,
    /// Bottom-right toast queue changed (added, pruned, or attention transition).
    toast_changed: bool,
    /// Top-level error banner or runtime error changed.
    error_changed: bool,
    /// 8 Hz Buddy animation frame advanced.
    buddy_tick_changed: bool,
    /// 20 Hz Sidebar breathing outline frame advanced (hidden Context Drawer `⌘B` or `NeedsAttention` Session card).
    sidebar_breathing_tick_changed: bool,
    /// Buddy picker popover or Tickets modal displaying animated Buddies is currently visible.
    buddy_overlay_visible: bool,
    /// 24 Hz Ambient visualization sliver frame advanced.
    ambient_tick_changed: bool,
    /// Tickets status bar relative age or spinner advanced.
    tickets_status_tick_changed: bool,
    /// Kanban or Ticket Detail modal overlay is currently visible.
    tickets_modal_visible: bool,
    /// Bottom Status Bar usage cache or Keep Alive environment changed.
    status_bar_changed: bool,
    /// Cmd+S System Monitor modal overlay is currently visible.
    system_monitor_visible: bool,
    /// Local Artifact hot-reload revision or error updated.
    artifact_reload_changed: bool,
}

/// Pure dirty-routing matrix mapping hot-path change flags to the minimal `PanelDirtyMask` (`RULE-024`, `RULE-027`).
///
/// Guarantees that active-terminal-only frames never invalidate Sidebar/RightDrawer/Ambient/StatusBar
/// and 24 Hz ambient / 8 Hz Buddy ticks never repaint the Terminal canvas.
const fn route_panel_dirty_mask(inputs: FrameDirtyInputs) -> PanelDirtyMask {
    let mut mask = PanelDirtyMask::NONE;
    if inputs.active_terminal_dirty {
        mask = mask.union(PanelDirtyMask::TERMINAL);
    }
    if inputs.chrome_dirty {
        mask = mask
            .union(PanelDirtyMask::SIDEBAR)
            .union(PanelDirtyMask::RIGHT_DRAWER)
            .union(PanelDirtyMask::STATUS_BAR);
    }
    if inputs.repo_sync_changed {
        mask = mask.union(PanelDirtyMask::RIGHT_DRAWER);
        if inputs.tickets_modal_visible {
            mask = mask.union(PanelDirtyMask::SHELL_CHROME);
        }
    }
    if inputs.toast_changed {
        mask = mask.union(PanelDirtyMask::SHELL_CHROME);
    }
    if inputs.error_changed {
        mask = mask
            .union(PanelDirtyMask::TERMINAL)
            .union(PanelDirtyMask::SHELL_CHROME);
    }
    if inputs.buddy_tick_changed {
        mask = mask.union(PanelDirtyMask::SIDEBAR);
        if inputs.buddy_overlay_visible {
            mask = mask.union(PanelDirtyMask::SHELL_CHROME);
        }
    }
    if inputs.sidebar_breathing_tick_changed {
        mask = mask.union(PanelDirtyMask::SIDEBAR);
    }
    if inputs.ambient_tick_changed {
        mask = mask.union(PanelDirtyMask::AMBIENT);
    }
    if inputs.tickets_status_tick_changed {
        mask = mask.union(PanelDirtyMask::RIGHT_DRAWER);
        if inputs.tickets_modal_visible {
            mask = mask.union(PanelDirtyMask::SHELL_CHROME);
        }
    }
    if inputs.status_bar_changed {
        mask = mask.union(PanelDirtyMask::STATUS_BAR);
        if inputs.system_monitor_visible {
            mask = mask.union(PanelDirtyMask::SHELL_CHROME);
        }
    }
    if inputs.artifact_reload_changed {
        mask = mask.union(PanelDirtyMask::RIGHT_DRAWER);
    }
    mask
}

/// Isolated cached GPUI view wrapper for the Left Sessions Sidebar (`AnyView::cached`).
struct SidebarPanelView {
    shell: WeakEntity<CockpitShell>,
}

impl Render for SidebarPanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shell) = self.shell.upgrade() else {
            return div().into_any_element();
        };
        shell.update(cx, |shell, shell_cx| {
            shell.render_sidebar_panel_view(window, shell_cx)
        })
    }
}

/// Isolated cached GPUI view wrapper for the Center Terminal canvas (`AnyView::cached`).
struct TerminalPanelView {
    shell: WeakEntity<CockpitShell>,
}

impl Render for TerminalPanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shell) = self.shell.upgrade() else {
            return div().into_any_element();
        };
        shell.update(cx, |shell, shell_cx| {
            let is_focused = shell.focus_handle.is_focused(window);
            shell
                .render_terminal_panel(is_focused, shell_cx)
                .into_any_element()
        })
    }
}

/// Isolated cached GPUI view wrapper for the top Ambient visualization bar (`AnyView::cached`).
struct AmbientPanelView {
    shell: WeakEntity<CockpitShell>,
}

impl Render for AmbientPanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shell) = self.shell.upgrade() else {
            return div().into_any_element();
        };
        shell.update(cx, |shell, shell_cx| {
            shell.render_ambient_panel_view(window, shell_cx)
        })
    }
}

/// Isolated cached GPUI view wrapper for the collapsible Unified Right Drawer (`AnyView::cached`).
struct RightDrawerPanelView {
    shell: WeakEntity<CockpitShell>,
}

impl Render for RightDrawerPanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shell) = self.shell.upgrade() else {
            return div().into_any_element();
        };
        shell.update(cx, |shell, shell_cx| {
            shell.render_right_drawer_panel_view(window, shell_cx)
        })
    }
}

/// Isolated cached GPUI view wrapper for the Bottom Status Bar (`AnyView::cached`).
struct StatusBarPanelView {
    shell: WeakEntity<CockpitShell>,
}

impl Render for StatusBarPanelView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shell) = self.shell.upgrade() else {
            return div().into_any_element();
        };
        shell.update(cx, |shell, shell_cx| {
            shell.render_status_bar_panel_view(shell_cx)
        })
    }
}

/// Observed bottom Artifact hover preview lifecycle state exposed to headless `sim-harness` visual tests (`#252`).
#[cfg(any(test, feature = "sim-harness"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimArtifactPreviewState {
    /// No bottom hover preview is currently active.
    Idle,
    /// Remote SSH fetch or offscreen `1440×900` `WKWebView` snapshot is currently in flight.
    Loading,
    /// Captured `1440×900` desktop screenshot `RenderImage` is ready and painted in GPUI.
    Ready,
    /// Preview resolution, SSH pull, or offscreen snapshot failed with a diagnostic message.
    Error(String),
}

/// Top-level GPUI desktop shell for OwO Mux.
///
/// Hosts the canonical Panel layout:
/// 1. Left Sidebar Panel (Hosts, Sessions with inline animated Buddies, and footer controls)
/// 2. Full-height Center interactive raw Terminal Panel
/// 3. Collapsible Unified Right Drawer with `Tickets | Artifacts` tab switcher
pub struct CockpitShell {
    /// Core multi-host session and terminal runtime behind compile-time adapter enums (`PROG-045`).
    runtime: AppRuntime,
    /// Inline Sidebar Buddy animation controller, sprite atlas, and frame-signature polling cache.
    buddies: BuddiesSliverState,
    /// Tracks macOS window activation so background Buddy polling pauses when unfocused.
    window_is_active: bool,
    /// Power assertion controller behind the compile-time `AppPowerAssertion` seam (`PROG-045`).
    keep_alive: KeepAliveController<AppPowerAssertion>,
    /// Monotonic timestamp when the active Keep Alive assertion was acquired, driving `☕ awake <dur>`.
    keep_alive_enabled_since: Option<Instant>,
    /// Latest IOKit power/display assertion or probe error surfaced through `get_keep_alive_status`.
    keep_alive_error: Option<String>,
    /// Event-driven macOS power-source and display-reconfiguration observer active while Keep Alive is enabled.
    power_env_observer: Option<MacOsPowerEnvironmentObserver>,
    /// Coalescing wakeup signal notified by `MacOsPowerEnvironmentObserver` callbacks on real power/display changes.
    power_env_wakeup_signal: WakeupSignal,
    /// Event-driven task waking strictly on macOS power/display notifications to re-probe off the UI thread.
    _power_env_wakeup_task: Task<()>,
    /// Fallback poll deadline used only when OS notification registration failed (`None` during normal event-driven operation).
    power_probe_fallback_next_ms: Option<u64>,
    /// Guards against overlapping background IOKit/CoreGraphics power probes.
    power_probe_in_flight: bool,
    /// Latches a follow-up power probe when a notification arrives while a previous probe is still in flight.
    power_probe_requeue: bool,
    /// Cached Left Sidebar child view entity (`AnyView::cached`).
    sidebar_view: Entity<SidebarPanelView>,
    /// Cached Center Terminal child view entity (`AnyView::cached`).
    terminal_view: Entity<TerminalPanelView>,
    /// Cached top Ambient Sliver child view entity (`AnyView::cached`).
    ambient_view: Entity<AmbientPanelView>,
    /// Cached Unified Right Drawer child view entity (`AnyView::cached`).
    right_drawer_view: Entity<RightDrawerPanelView>,
    /// Cached Bottom Status Bar child view entity (`AnyView::cached`).
    status_bar_view: Entity<StatusBarPanelView>,
    /// Suppresses blanket child-panel fan-out in `_self_notify_subscription` when `notify_panels` intentionally targets `SHELL_CHROME` alone.
    pending_scoped_shell_notify: bool,
    /// Fans out cold-path `CockpitShell::cx.notify()` calls to all cached child panels so focus/theme/settings/modal updates never go stale.
    _self_notify_subscription: Subscription,
    /// Invalidates `terminal_view` immediately when `focus_handle` gains keyboard focus.
    _terminal_focus_subscription: Subscription,
    /// Invalidates `terminal_view` immediately when `focus_handle` loses keyboard focus.
    _terminal_blur_subscription: Subscription,
    /// GPUI focus handle kept on the shell root so terminal keystrokes and shortcuts route reliably.
    focus_handle: FocusHandle,
    /// Cached shared `Arc<TerminalSnapshot>` for the active Session, refreshed only when `snapshot_dirty` or resized.
    cached_snapshot: Option<Arc<TerminalSnapshot>>,
    /// Marks `cached_snapshot` stale after active-Session PTY output, resize, input, scroll, or Session switches.
    snapshot_dirty: bool,
    /// Cached `(scale_factor_bits, font_size_bits, font_family_hash, measured_cell_width)` avoiding per-frame CoreText `"M"` shaping.
    cached_cell_width: Option<(u32, u32, u64, Pixels)>,
    /// Tracks whether `focus_handle` currently holds keyboard focus for 0 Hz idle cursor-blink gating.
    terminal_is_focused: bool,
    /// Active cursor blink visibility phase (`true` = drawn, `false` = hidden during blink-off half-period).
    cursor_blink_visible: bool,
    /// Monotonic millisecond deadline of the next cursor blink toggle, or `None` when steady/idle.
    cursor_blink_next_toggle_ms: Option<u64>,
    /// Monotonic millisecond deadline of the next 20 Hz Sidebar breathing tick, or `None` when idle (`0 Hz`).
    sidebar_breathing_next_ms: Option<u64>,
    /// `true` while `mouse_hide_while_typing` has hidden the pointer over the terminal surface until the next mouse move.
    mouse_hidden_while_typing: bool,
    /// Bounded per-`RowId` GPUI `ShapedLine` cache shared with the terminal canvas paint closure.
    shaped_row_cache: Rc<RefCell<ShapedRowCache>>,
    /// Cached terminal geometry, drag/click selection state, and right-click context menu anchor.
    terminal_selection: TerminalSelectionState,
    /// Latest window-coordinate pointer position recorded while hovering inside the terminal surface.
    last_terminal_pointer_position: Option<Point<Pixels>>,
    /// Currently `Cmd`-hovered safe terminal URL and its viewport cell underline spans, if any.
    hovered_terminal_link: Option<TerminalLinkSpan>,
    /// Active inline rename editor state for a Sidebar Session row or Folder header, if any.
    sidebar_rename: Option<InlineSidebarRename>,
    /// Current 2-state display mode of the Left Sessions Sidebar (`Expanded` or `Condensed`).
    sidebar_mode: SidebarMode,
    /// Active right-click context menu target and window coordinates inside the Left Sessions Sidebar, if any.
    sidebar_context_menu: Option<(SidebarContextMenuTarget, Point<Pixels>)>,
    /// Active floating Buddy character picker targeting a Sidebar Session row, if any.
    buddy_picker: Option<BuddyCharacterPickerState>,
    /// Rapid-click streak tracker backing the 8-click `"Choose Character"` Easter egg unlock.
    easter_egg_clicks: EasterEggClickTracker,
    /// Active or threshold-armed Sidebar Session drag-reorder interaction shared by Expanded and Condensed modes.
    sidebar_drag: Option<SessionDragReorderState>,
    /// Window-coordinate vertical spans of rendered Sidebar Session items populated during GPUI `prepaint`.
    sidebar_item_spans: Rc<RefCell<Vec<SidebarItemSpan>>>,
    /// Resolved path to `~/Library/Application Support/owo-mux/sessions.json`, if `$HOME` is set.
    sessions_state_path: Option<PathBuf>,
    /// Resolved path to `~/Library/Application Support/owo-mux/session-history.json`, if `$HOME` is set.
    session_history_path: Option<PathBuf>,
    /// Deduplicated, capped history of recently closed Sessions persisted to `session-history.json`.
    session_history: SessionHistory,
    /// Guards against overwriting a future-schema `session-history.json` after an `UnsupportedVersion` load failure.
    session_history_persist_enabled: bool,
    /// Persisted local/remote `tmux` Session metadata paired with original `sessions.json` slot indices waiting for adoption.
    pending_remote_sessions: Vec<(usize, PersistedSession)>,
    /// Original `sessions.json` slot indices for restored/adopted live Sessions, cleared once the user manually reorders.
    live_saved_session_slots: HashMap<SessionId, usize>,
    /// Tracks whether the user manually reordered Sessions after startup so late remote adoption never overrides manual order.
    user_reordered_sessions: bool,
    /// `tmux`-backed Hosts (local and remote) whose initial `list-panes` sync has already pruned stale persisted entries.
    pruned_remote_hosts: HashSet<HostId>,
    /// Per-Host sets of remote `tmux` pane IDs explicitly closed/detached by the user so restarts never re-adopt them.
    dismissed_remote_panes: BTreeMap<HostId, BTreeSet<String>>,
    /// Remote Hosts that already had saved Sessions or dismissed panes in `sessions.json` on startup.
    saved_remote_roster_hosts: HashSet<HostId>,
    /// Live remote `tmux` panes left unattached (dismissed or outside the saved Host roster) for on-demand attach.
    unadopted_remote_panes: Vec<DiscoveredRemotePane>,
    /// When `true`, spawns one default local shell if all configured `tmux` Hosts settle with zero open Sessions.
    startup_fallback_shell_pending: bool,
    /// Tracks whether the user explicitly changed Session focus after startup so late remote adoption never steals focus.
    user_switched_session: bool,
    /// Tracks whether `persist_sessions_on_quit` already flushed state during app shutdown so `Drop` avoids duplicate I/O.
    persisted_on_shutdown: bool,
    /// Coalescing `QOS_CLASS_UTILITY` background writer offloading atomic persistence off the GPUI main thread.
    persistence_worker: PersistenceWorker,
    /// Optional fail-closed OwO Terminal S1-Audio hardware state bridge (`None` when `[terminal_bridge].enabled = false`).
    terminal_bridge: Option<TerminalBridgeController>,
    /// Fingerprint of all live Session titles and working directories for debounced `sessions.json` saves.
    last_sessions_cwd_hash: u64,
    /// Monotonic timestamp when a title or working-directory change first dirtied persisted session state.
    sessions_cwd_dirty_since_ms: Option<u64>,
    /// Sub-line vertical scroll remainder carried across high-resolution macOS trackpad wheel events.
    scroll_pixel_remainder: f32,
    /// Monotonic counter appended to default labels of newly spawned Sessions (`#2`, `#3`, ...).
    next_session_label_number: u64,
    /// Docked WKWebView Artifact Panel host managing local HTML/WASM serving and hot-reload.
    artifact_panel: ArtifactPanelHost,
    /// Isolated loopback `ArtifactServer` host serving local HTML files to the offscreen hover-preview snapshotter (`#236`, `#252`).
    artifact_preview_host: ArtifactPanelHost,
    /// Reusable offscreen `1440×900` macOS `WKWebView` desktop snapshotter initialized lazily on first hover (`#252`).
    artifact_snapshotter: OffscreenArtifactSnapshotter,
    /// Bounded 24-entry LRU cache of captured `1440×900` desktop thumbnail `RenderImage`s keyed by `(target, revision)` (`#252`).
    artifact_snapshot_cache: ArtifactSnapshotCache,
    /// Debounced hover-preview state machine tracking hovered row, grace timers, and async preview loads (`#236`, `#252`).
    artifact_hover_preview: ArtifactHoverPreviewState,
    /// Active GPUI timer task driving hover preview debounce (`160 ms`) or leave grace (`120 ms`), cancelled on drop (`#236`).
    artifact_preview_timer_task: Option<Task<()>>,
    /// Active GPUI async wakeup task awaiting completion of the current offscreen `WKWebView` snapshot, cancelled on drop (`#252`).
    artifact_preview_snapshot_task: Option<Task<()>>,
    /// Optional top-middle native GPUI ambient visualization bar host.
    ambient_sliver: AmbientSliverHost,
    /// Resolved path to `~/Library/Application Support/owo-mux/ambient.json`, if `$HOME` is set.
    ambient_state_path: Option<PathBuf>,
    /// Resolved path to `~/Library/Application Support/owo-mux/settings.json`, if `$HOME` is set.
    settings_path: Option<PathBuf>,
    /// Resolved path to `~/.config/owo/mux.toml` used for persisting Host additions/removals.
    host_config_path: Option<PathBuf>,
    /// User-configured application preferences persisted atomically to `settings.json`.
    app_settings: AppSettings,
    /// Modular local custom asset registry (`~/Library/Application Support/owo-mux/assets/`).
    assets: AssetRegistry,
    /// Active saved custom palette slug overriding `theme_preset`, persisted in `assets/selections.json`.
    custom_palette_id: Option<String>,
    /// Pre-decoded animated multi-state custom Buddy characters keyed by asset slug.
    custom_buddy_characters: BTreeMap<String, Arc<CustomBuddyCharacter>>,
    /// Pre-decoded visible local Buddy sprite packs loaded from `assets/packs/`.
    local_buddy_packs: Vec<Arc<LocalBuddyPack>>,
    /// Lazily initialized `0o700` temp cache retaining remote SSH-pulled HTML files until app quit (`Drop`/`cleanup`).
    remote_artifact_cache: Option<Arc<RemoteArtifactCache>>,
    /// Session-scoped index of already-pulled remote artifacts keyed by normalized `RemoteArtifactRequest` for instant hover previews (`#236`).
    cached_remote_artifacts: HashMap<RemoteArtifactRequest, FetchedRemoteArtifact>,
    /// Monotonic generation tracker suppressing stale async remote SSH Artifact pulls.
    remote_artifact_fetch: RemoteArtifactFetchTracker,
    /// Unified user-resized width override and active drag session for the right drawer.
    right_drawer_resize: RightPanelResizeState,
    /// Latest top-level runtime or startup error mirrored in `get_state` and surfaced via Error toasts.
    last_error: Option<String>,
    /// Last `last_error` value already surfaced as a bottom-right Error toast so repeated renders never spam duplicates.
    last_toasted_error: Option<String>,
    /// Pure-Rust bottom-right toast queue, deduplication, auto-dismiss deadlines, and Session attention transition tracker.
    toasts: ToastCenter,
    /// Audio bell player behind the compile-time `AppBellPlayer` seam (`PROG-045`).
    bell_player: AppBellPlayer,
    /// Right-hand Tickets Panel state, caches, background sync handles, and Dispatch launcher.
    tickets: TicketsPanelState,
    /// Tracks previous `PanelSlot::Tickets` visibility so hidden-to-visible transitions trigger stale auto-refresh once.
    tickets_was_visible: bool,
    /// Tracks previous `PanelSlot::Artifact` visibility so hidden-to-visible transitions trigger proactive existence checks once.
    artifacts_was_visible: bool,
    /// Owned non-blocking `Utility`-QoS task probing remote SSH artifact existence for the active Session.
    artifact_probe_task: Option<Task<()>>,
    /// Monotonic generation counter invalidating stale async remote artifact existence probes on session switch or refresh.
    artifact_probe_generation: u64,
    /// Active Session currently undergoing a remote artifact existence probe to avoid duplicate concurrent probes.
    in_flight_artifact_probe_session: Option<SessionId>,
    /// Parsed `[[hosts]]` SSH configs indexed by `HostId` for remote git probes and worktree dispatch.
    remote_host_configs: HashMap<HostId, RemoteHostConfig>,
    /// Last observed `(active_session_id, host_id, normalized_cwd)` used to short-circuit redundant repo syncs.
    last_active_session_cwd: Option<(SessionId, HostId, Option<String>)>,
    /// Currently active named `ThemePreset` (`Midnight`, `Dusk`, etc.) exposed to MCP customization.
    theme_preset: ThemePreset,
    /// Resolved RGB hex palette derived from `theme_preset` plus any MCP color overrides.
    theme_colors: ThemeColors,
    /// Custom Rust -> WASM visualization Panels registered via MCP `register_wasm_panel`, keyed by id.
    registered_wasm_panels: BTreeMap<String, RegisteredWasmPanel>,
    /// Identifier of the registered WASM Panel currently loaded in the Artifact Panel, if any.
    active_wasm_panel_id: Option<String>,
    /// Selected non-tab Context Drawer tile (`Control` or `Wasm`), or `None` when a `RightDrawerTab` is active.
    active_context_override: Option<ContextPluginId>,
    /// Tickets currently undergoing background worktree creation to block duplicate concurrent dispatches.
    in_flight_dispatches: HashSet<TicketId>,
    /// Active Sessions with a coordinated Ticket dispatch paste awaiting its delayed `\r` submit.
    #[expect(
        dead_code,
        reason = "Retained intact while Tickets UI Dispatch buttons are removed (#174)"
    )]
    in_flight_coordinated_dispatches: HashSet<SessionId>,
    /// Monotonic sequence counter generating unique remote staging directory identifiers per drop.
    next_file_drop_sequence: u64,
    /// Active background remote file-drop transfers keyed by drop sequence -> Host label for the floating status overlay.
    in_flight_remote_drops: BTreeMap<u64, String>,
    /// Defers `focus_handle.focus(window)` to the next `render` pass when an MCP command focuses a Session without a `Window` handle.
    pending_terminal_focus: bool,
    /// Handle to the shell's GPUI window used to bring OwO Mux to the macOS foreground on demand.
    window_handle: AnyWindowHandle,
    /// CoreGraphics `CGWindowID` (`NSWindow.windowNumber`) for this main cockpit window on macOS.
    main_window_id: Option<u32>,
    /// Shared single-instance handle slot for the native macOS Settings window.
    settings_slot: Rc<Cell<Option<WindowHandle<SettingsWindow>>>>,
    /// Shared live CoreGraphics `CGWindowID` published by the open `SettingsWindow`.
    settings_window_id: Rc<Cell<Option<u32>>>,
    /// Pending Settings window tab requested via `navigate_ui` (`settings open --tab <tab>`) for `SettingsWindow` to apply.
    requested_settings_tab: Option<SettingsTab>,
    /// Shared lock-free UI loop heartbeat updated on wakeups and deadline ticks so `control.sock` health probes never block on GPUI.
    ui_heartbeat: Arc<UiHeartbeat>,
    /// Receiving end of control commands forwarded from `UnixControlListener`.
    control_rx: Option<mpsc::Receiver<PendingControlRequest>>,
    /// Owned `0o600` Unix control socket listener; dropped on shutdown to stop accepting and unlink `control.sock`.
    _control_listener: Option<UnixControlListener>,
    /// Monotonic shell launch timestamp used to compute `elapsed_ms()` for timers and Buddy animations.
    started_at: Instant,
    /// GPUI window-activation observer subscription kept alive for the lifetime of the shell.
    _activation_subscription: Subscription,
    /// Shared coalescing wakeup signal passed to PTY and `tmux -C` reader/worker threads.
    pty_wakeup_signal: WakeupSignal,
    /// Monotonic generation bumped on window deactivation so stale `on_next_frame` callbacks become no-ops.
    frame_drain_generation: u64,
    /// Generation and arming timestamp of the currently armed `CVDisplayLink` `on_next_frame` drain, if any.
    active_frame_drain: Option<(u64, Instant)>,
    /// `true` when additional PTY/tmux wakeups arrived while a frame drain was already armed.
    pty_drain_pending_for_frame: bool,
    /// Currently scheduled monotonic millisecond target of `deadline_timer_task`, if any.
    scheduled_deadline_ms: Option<u64>,
    /// Event-driven task waking immediately on PTY/tmux output, exit, discovery, or metadata updates.
    _pty_wakeup_task: Task<()>,
    /// Event-driven task waking immediately on `control.sock` JSON-RPC requests.
    _control_wakeup_task: Task<()>,
    /// Sleep-until-next-deadline timer task driving Buddy frame boundaries, silence/telemetry timers, debounced saves, power probes, and idle heartbeats.
    deadline_timer_task: Option<Task<()>>,
    /// Lazy 350 ms background hot-reload task active ONLY while a local HTML/WASM Artifact is mounted.
    hot_reload_task: Option<Task<()>>,
    /// Active Cmd+K fuzzy search & command palette modal state, present only while open.
    command_palette: Option<CommandPaletteState>,
    /// Active Cmd+Shift+S Session Tracker & History modal state, present only while open.
    session_tracker: Option<SessionTrackerState>,
    /// Lifecycle and zoom animation state for the 4-column Tickets Kanban board pop-up modal.
    kanban_modal: ZoomModalState,
    /// Lifecycle and zoom animation state for the clickable Ticket Detail pop-up modal layered above Kanban.
    ticket_detail_modal: TicketDetailModalState,
    /// Pending interactive Session close confirmation dialog, present only while awaiting user Cancel/Confirm.
    close_confirm_modal: Option<CloseSessionConfirmModal>,
    /// Active Cmd+S multi-Host System Monitor modal state, present only while open.
    system_monitor: Option<SystemMonitorState>,
    /// Background 1 Hz Utility-QoS polling task active strictly while `system_monitor` is open (0 Hz when closed).
    system_monitor_poll_task: Option<Task<()>>,
    /// Monotonic generation counter invalidating in-flight System Monitor samples on Host switch or modal close.
    system_monitor_generation: u64,
    /// Per-Host cached agent usage TSV state powering the Bottom Status Bar without blocking the UI thread.
    status_bar_usage_by_host: BTreeMap<HostId, CachedHostUsage>,
    /// Per-Host latest `SystemMetricsSnapshot` powering Bottom Status Bar CPU/RAM/Disk stats and instant `⌘S` System Monitor opens.
    last_system_metrics_by_host: BTreeMap<HostId, owo_mux_core::SystemMetricsSnapshot>,
    /// Per-Session cached direct `agy` transcript context (`ctx%`, tokens, model label) powering fallback telemetry.
    status_bar_agy_context_by_session: HashMap<SessionId, AgySessionContext>,
    /// Background 10 s Utility-QoS usage refresh task active strictly while visible, window active, and plan segments enabled (0 Hz otherwise).
    status_bar_usage_poll_task: Option<Task<()>>,
    /// Host identifier currently targeted by `status_bar_usage_poll_task`, if running.
    status_bar_usage_poll_host_id: Option<HostId>,
    /// Monotonic generation counter invalidating stale Bottom Status Bar usage refreshes on Host switch, hide, or blur.
    status_bar_usage_poll_generation: u64,
    /// Owned one-shot background Utility-QoS task running immediate `⌘R` metrics, plan usage, and `agy` transcript probes.
    manual_refresh_task: Option<Task<()>>,
    /// Monotonic generation counter superseding overlapping `⌘R` full-refresh background probes.
    manual_refresh_generation: u64,
    /// 30-second per-`(HostId, root_dir)` cache and generation tracker for off-thread workspace file indexing.
    file_index_cache: FileIndexCache,
    /// `(HostId, root_dir)` currently being scanned by `file_index_task` to deduplicate overlapping scans.
    in_flight_file_index_key: Option<(HostId, String)>,
    /// Owned background workspace file indexing task replaced when switching workspace targets.
    file_index_task: Option<Task<()>>,
    /// `true` strictly when constructed via `CockpitShell::new_simulated`, disabling live OS/SSH/GitHub background pollers (`PROG-045`).
    sim_mode: bool,
    /// Deterministic per-Host `SystemMetricsSnapshot` map served to System Monitor in `sim_mode`.
    #[cfg(any(test, feature = "sim-harness"))]
    sim_system_metrics: BTreeMap<HostId, owo_mux_core::SystemMetricsSnapshot>,
    /// Fixed Unix epoch milliseconds powering deterministic Session Tracker relative ages in `sim_mode`.
    #[cfg(any(test, feature = "sim-harness"))]
    sim_epoch_ms: u64,
    /// Owned RAII handle retaining temporary local sample HTML artifacts for the lifetime of a simulated shell.
    #[cfg(any(test, feature = "sim-harness"))]
    _sim_artifact_temp_dir: Option<Arc<SimTempArtifactDir>>,
    /// Parsed `[bridges]` and `[ui].hide_uninstalled_addons` configuration from `mux.toml`.
    bridges_config: BridgesConfig,
    /// Cached passive local detection flag for `OwO Speak` (re-probed on startup, `⌘R`, and 5 s background cadence).
    speak_installed: bool,
    /// Inline per-addon installation status, background lifecycle progress, error text, and `Learn more` state.
    addons_state: AddonLifecycleState,
    /// Active E-core background install/uninstall tasks keyed by `OwOAddonId::ALL` slot index.
    addon_lifecycle_tasks: [Option<Task<()>>; 4],
    /// Read-only `OwO Speak` `Dictation` right-drawer tab state.
    transcripts_panel: TranscriptsPanelState,
    /// Active E-core background task querying `OwO Speak` `control.sock`.
    speak_fetch_task: Option<Task<()>>,
    /// True while an E-core `OwO Speak` fetch is currently in flight (guards against overlapping background polls).
    speak_fetch_in_flight: bool,
    /// Last metadata-only `SpeakStoreFingerprint` captured via `symlink_metadata` (zero plaintext reads).
    speak_last_fingerprint: Option<SpeakStoreFingerprint>,
    /// Monotonic millisecond timestamp of the last `SpeakStoreFingerprint` metadata check.
    speak_last_fingerprint_check_ms: Option<u64>,
    /// Monotonic millisecond timestamp of the last full E-core `control.sock` poll.
    speak_last_full_poll_ms: Option<u64>,
    /// Monotonic millisecond timestamp of the last passive `detect_owo_speak_installed` probe.
    speak_last_install_probe_ms: Option<u64>,
}

/// Pre-validated simulated shell state produced prior to infallible GPUI entity creation (`RULE-025`).
#[cfg(any(test, feature = "sim-harness"))]
struct PreparedSimulatedShell {
    runtime: CockpitRuntime<AppSessionBackend, AppTerminalBackend>,
    buddies: BuddiesSliverState,
    app_settings: AppSettings,
    theme_preset: ThemePreset,
    theme_colors: ThemeColors,
    tickets: TicketsPanelState,
    tickets_was_visible: bool,
    artifacts_was_visible: bool,
    keep_alive: KeepAliveController<AppPowerAssertion>,
    keep_alive_enabled_since: Option<Instant>,
    status_bar_usage_by_host: BTreeMap<HostId, CachedHostUsage>,
    artifact_panel: ArtifactPanelHost,
    artifact_preview_host: ArtifactPanelHost,
    ambient_sliver: AmbientSliverHost,
    sidebar_mode: SidebarMode,
    last_sessions_cwd_hash: u64,
    next_session_label_number: u64,
    session_history: SessionHistory,
    sim_system_metrics: BTreeMap<HostId, owo_mux_core::SystemMetricsSnapshot>,
    sim_epoch_ms: u64,
    artifact_temp_dir: Option<Arc<SimTempArtifactDir>>,
}

/// Raw recent lines sampled per Session before blank/chrome filtering and deduplication (2x the per-Session cap ensures dense output still fills the cap) (`PROG-051`).
const RAW_TERMINAL_SNAPSHOT_LINES_PER_SESSION: usize = MAX_TERMINAL_SNAPSHOT_LINES_PER_SESSION * 2;

impl CockpitShell {
    /// Initializes the desktop shell with default launch options.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_with_options(LaunchOptions::default(), window, cx)
    }

    /// Initializes the desktop shell, restores persisted local Sessions (or spawns a default local PTY Session),
    /// starts the `0o600` control Unix domain socket listener, and arms event-driven PTY/control wakeups and deadline timers.
    pub fn new_with_options(
        options: LaunchOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_options_and_settings_slot(
            options,
            Rc::new(Cell::new(None)),
            Rc::new(Cell::new(None)),
            window,
            cx,
        )
    }

    /// Initializes the desktop shell with shared single-instance `SettingsWindow` handle and `CGWindowID` cells.
    pub fn new_with_options_and_settings_slot(
        options: LaunchOptions,
        settings_slot: Rc<Cell<Option<WindowHandle<SettingsWindow>>>>,
        settings_window_id: Rc<Cell<Option<u32>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let main_window_id = macos_window::cg_window_id_from_window(window);
        let initial_size = TerminalSize::new_clamped(
            INITIAL_TERMINAL_COLS,
            INITIAL_TERMINAL_ROWS,
            INITIAL_CELL_WIDTH_PX,
            INITIAL_CELL_HEIGHT_PX,
        );
        let mut last_error: Option<String> = None;
        let host_config_path = OwoMuxConfig::default_path();
        let loaded_config = match OwoMuxConfig::load_default() {
            Ok(config) => config,
            Err(err) => {
                last_error = Some(err.to_string());
                OwoMuxConfig::default()
            }
        };
        let (pty_wakeup_signal, pty_wakeup_rx) = wakeup_channel();
        let (control_wakeup_signal, control_wakeup_rx) = wakeup_channel();
        let home_dir = std::env::var("HOME")
            .ok()
            .filter(|home| !home.trim().is_empty());
        let sessions_state_path = home_dir
            .as_deref()
            .map(|home| default_sessions_state_path(Path::new(home)));
        let local_host_config = loaded_config.resolved_local_host();
        let local_host = local_host_config.to_host();
        let effective_remote_hosts = loaded_config.effective_remote_hosts();
        let configured_remote_host_ids: HashSet<HostId> = effective_remote_hosts
            .iter()
            .map(|cfg| cfg.id.clone())
            .collect();
        let has_adopting_remote_hosts = effective_remote_hosts
            .iter()
            .any(|cfg| cfg.adopt_existing_sessions);
        let loaded_sessions_state = load_startup_sessions_state(sessions_state_path.as_deref());
        let bootstrap_local_tmux = should_bootstrap_local_tmux_session(
            loaded_sessions_state.as_ref(),
            &local_host.id,
            &configured_remote_host_ids,
            has_adopting_remote_hosts,
        );
        let (tickets_config, config_error) = match load_tickets_config() {
            Ok(config) => (config, None),
            Err(err) => (TicketsConfig::default(), Some(err.to_string())),
        };
        let terminal_bridge_config = match TerminalBridgeConfig::load_default() {
            Ok(config) => config,
            Err(err) => {
                if last_error.is_none() {
                    last_error = Some(err.to_string());
                }
                TerminalBridgeConfig::default()
            }
        };
        let terminal_bridge = TerminalBridgeController::start_if_enabled(terminal_bridge_config);
        let bridges_config = match BridgesConfig::load_default() {
            Ok(config) => config,
            Err(err) => {
                if last_error.is_none() {
                    last_error = Some(err.to_string());
                }
                BridgesConfig::default()
            }
        };
        let scrubbed_env_vars = tickets_config.agents.all_scrub_env_vars();
        let extra_telemetry_keywords = tickets_config.agents.all_telemetry_keywords();
        let installed_agents = detect_installed_agents(&tickets_config.agents);
        let local_backend = LocalSessionBackend::from_config_with_wakeup_bootstrap_and_scrub_env(
            &local_host_config,
            pty_wakeup_signal.clone(),
            bootstrap_local_tmux,
            scrubbed_env_vars,
        );
        let multi_backend =
            MultiHostSessionBackend::with_local_backend(local_host.id.clone(), local_backend);
        let mut runtime = CockpitRuntime::new(
            local_host,
            AppSessionBackend::live(multi_backend),
            initial_size,
            AppTerminalBackend::new_live,
        );
        runtime.set_extra_telemetry_keywords(extra_telemetry_keywords);

        let mut remote_host_configs: HashMap<HostId, RemoteHostConfig> = HashMap::new();
        let mut ordered_remote_host_configs: Vec<RemoteHostConfig> = Vec::new();
        for remote_host_config in effective_remote_hosts {
            let host = remote_host_config.to_host();
            let host_id = host.id.clone();
            // Construct remote backend BEFORE registering Host in controller (PROG-064).
            let remote_backend = match RemoteTmuxSessionBackend::new_with_wakeup(
                remote_host_config.clone(),
                pty_wakeup_signal.clone(),
            ) {
                Ok(backend) => backend,
                Err(err) => {
                    if last_error.is_none() {
                        last_error = Some(err.to_string());
                    }
                    continue;
                }
            };
            if let Err(err) = runtime.register_host(host) {
                if last_error.is_none() {
                    last_error = Some(err.to_string());
                }
                continue;
            }
            remote_host_configs.insert(host_id.clone(), remote_host_config.clone());
            ordered_remote_host_configs.push(remote_host_config.clone());
            runtime
                .session_backend_mut()
                .add_remote_host(host_id, remote_backend);
        }

        let mut tickets = TicketsPanelState::new(tickets_config, config_error);
        tickets.installed_agents = installed_agents;
        if !ordered_remote_host_configs.is_empty() {
            tickets.source = Arc::new(GhTicketSource::with_prioritized_remote_hosts(
                &ordered_remote_host_configs,
                Some(&tickets.config.default_host),
            ));
        }

        let mut buddies = BuddiesSliverState::new();
        let session_history_path = home_dir
            .as_deref()
            .map(|home| default_session_history_path(Path::new(home)));
        let (session_history, session_history_persist_enabled) =
            restore_startup_session_history(session_history_path.as_deref());
        let ambient_state_path = home_dir
            .as_deref()
            .map(|home| default_ambient_state_path(Path::new(home)));
        let settings_path = home_dir
            .as_deref()
            .map(|home| default_settings_path(Path::new(home)));
        let mut app_settings = restore_startup_settings(settings_path.as_deref());
        sync_app_settings_terminal_font_size(&mut app_settings);
        let (theme_preset, mut theme_colors) = match apply_startup_app_settings(
            &mut runtime,
            &mut buddies.controller,
            &app_settings,
        ) {
            Ok(theme) => theme,
            Err(err) => {
                if last_error.is_none() {
                    last_error = Some(err.to_string());
                }
                (ThemePreset::default(), ThemeColors::default())
            }
        };
        let (assets, startup_selections) = match home_dir
            .as_deref()
            .map(|home| default_assets_dir(Path::new(home)))
        {
            Some(dir) => {
                let registry = match AssetRegistry::load_from_dir(&dir) {
                    Ok(reg) => reg,
                    Err(err) => {
                        eprintln!(
                            "owo-mux failed to load local assets registry ({}): {err}",
                            dir.display()
                        );
                        AssetRegistry::in_memory()
                    }
                };
                let selections = match AssetRegistry::load_selections(&dir) {
                    Ok(sel) => sel,
                    Err(err) => {
                        eprintln!(
                            "owo-mux failed to load asset selections ({}): {err}",
                            dir.display()
                        );
                        ActiveAssetSelections::default()
                    }
                };
                (registry, selections)
            }
            None => (AssetRegistry::in_memory(), ActiveAssetSelections::default()),
        };
        let mut custom_buddy_characters: BTreeMap<String, Arc<CustomBuddyCharacter>> =
            BTreeMap::new();
        for (id, asset) in assets.buddies() {
            match asset.to_character(decode_custom_buddy_png) {
                Ok(character) => {
                    custom_buddy_characters.insert(id.clone(), character);
                }
                Err(err) => {
                    eprintln!("owo-mux failed to decode custom buddy `{id}`: {err}");
                }
            }
        }
        let local_buddy_packs =
            decode_visible_local_buddy_packs(&assets, app_settings.easter_egg_packs_unlocked);
        let custom_palette_id = startup_selections
            .palette_id
            .filter(|id| assets.palette(id).is_some());
        if let Some(ref palette_id) = custom_palette_id
            && let Some(palette) = assets.palette(palette_id)
        {
            theme_colors = palette
                .colors
                .with_attention_color(app_settings.attention_color);
            runtime.apply_terminal_config(app_settings.terminal.to_vt_config(&theme_colors));
        }
        if let Some(ref pack_id) = startup_selections.workspace_pack_id
            && let Some(pack) = local_buddy_packs.iter().find(|p| p.id() == pack_id)
        {
            buddies
                .controller
                .set_active_local_pack(Some(Arc::clone(pack)));
        }
        if let Some(ref buddy_id) = startup_selections.workspace_buddy_id
            && let Some(character) = resolve_buddy_character_by_id(
                &custom_buddy_characters,
                &local_buddy_packs,
                buddy_id,
            )
        {
            buddies.controller.set_active_custom_buddy(Some(character));
        }
        let mut initial_ambient_state =
            restore_startup_ambient_state(ambient_state_path.as_deref());
        let startup_custom_ambient = initial_ambient_state
            .custom_ambient_id()
            .and_then(|id| assets.ambient(id))
            .cloned()
            .map(Arc::new);
        if initial_ambient_state.custom_ambient_id().is_some() && startup_custom_ambient.is_none() {
            initial_ambient_state.set_custom_ambient_id(None);
        }
        let RestoredStartupSessions {
            pending_remote_sessions,
            live_saved_session_slots,
            next_session_label_number,
            sidebar_mode,
            dismissed_remote_panes,
            saved_remote_roster_hosts,
            startup_fallback_shell_pending,
            restored_custom_buddies,
        } = restore_startup_sessions(
            &mut runtime,
            &mut buddies,
            loaded_sessions_state,
            StartupRestoreOptions {
                home_dir: home_dir.as_deref(),
                default_sidebar_mode: app_settings.default_sidebar_mode.to_sidebar_mode(),
                agents: &tickets.config.agents,
                dangerously_skip_permissions: app_settings.dangerously_skip_permissions,
            },
            &mut last_error,
        );
        for (session_id, custom_id) in restored_custom_buddies {
            if let Some(character) = resolve_buddy_character_by_id(
                &custom_buddy_characters,
                &local_buddy_packs,
                &custom_id,
            ) {
                buddies
                    .controller
                    .set_custom_character_override(session_id, character);
            }
        }
        let last_sessions_cwd_hash = compute_sessions_cwd_hash(runtime.controller());
        let window_is_active = window.is_window_active();
        if let Err(err) = runtime.set_window_focused(window_is_active)
            && last_error.is_none()
        {
            last_error = Some(err.to_string());
        }

        let mut keep_alive = KeepAliveController::new(AppPowerAssertion::live());
        let keep_alive_error = if app_settings.keep_alive_enabled {
            let err = enable_startup_keep_alive(&mut keep_alive);
            if let Some(ref err_msg) = err {
                eprintln!("owo-mux failed to enable default Keep Alive assertion: {err_msg}");
            }
            err
        } else {
            None
        };
        let keep_alive_enabled_since = keep_alive.is_enabled().then(Instant::now);

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);
        let window_handle = window.window_handle();
        let ui_heartbeat = Arc::new(UiHeartbeat::new_now());

        let activation_subscription = cx.observe_window_activation(window, |shell, window, cx| {
            let was_active = shell.window_is_active;
            let is_active = window.is_window_active();
            shell.window_is_active = is_active;
            shell.ambient_sliver.set_window_active(is_active);
            if !is_active {
                shell.mouse_hidden_while_typing = false;
                shell.cursor_blink_next_toggle_ms = None;
                shell.cursor_blink_visible = true;
                shell.close_command_palette_on_blur();
                shell.close_session_tracker_on_blur();
                let kanban_snapped = shell.kanban_modal.snap_on_blur();
                let detail_snapped = shell.ticket_detail_modal.snap_on_blur();
                if kanban_snapped || detail_snapped {
                    shell.sync_modal_webview_occlusion();
                }
                shell.terminal_selection.end_interaction();
                shell.sidebar_drag = None;
                shell.sidebar_context_menu = None;
                shell.buddy_picker = None;
                shell.tickets.dismiss_runbook_popover();
                shell.dismiss_artifact_hover_preview_internal();
                if shell.right_drawer_resize.end_drag() {
                    shell.artifact_panel.invalidate_bounds();
                }
                shell.frame_drain_generation = shell.frame_drain_generation.wrapping_add(1);
                shell.active_frame_drain = None;
                if shell.pty_drain_pending_for_frame {
                    shell.pty_drain_pending_for_frame = false;
                    shell.pty_wakeup_signal.signal();
                }
            }
            let now_ms = shell.elapsed_ms();
            if is_active {
                shell.reset_cursor_blink_solid(now_ms);
            }
            shell.runtime.set_timestamp_ms(now_ms);
            if let Err(err) = shell.runtime.set_window_focused(is_active) {
                shell.last_error = Some(err.to_string());
            }
            if !was_active && is_active && shell.is_tickets_visible() {
                shell.maybe_auto_refresh_stale_tickets(cx);
            }
            shell.sync_status_bar_usage_poll_task(cx);
            shell.reschedule_deadline_timer(cx);
            cx.notify();
        });

        let pty_wakeup_for_task = pty_wakeup_signal.clone();
        let pty_wakeup_task = cx.spawn(async move |this, cx| {
            loop {
                pty_wakeup_rx.wait().await;
                let step = this.update(cx, |shell, cx| {
                    shell.ui_heartbeat.record_now();
                    let frame_drain_fresh =
                        shell.active_frame_drain.is_some_and(|(_, armed_at)| {
                            armed_at.elapsed() < FRAME_DRAIN_STALE_TIMEOUT
                        });
                    if shell.window_is_active && frame_drain_fresh {
                        shell.pty_drain_pending_for_frame = true;
                        return None;
                    }
                    shell.active_frame_drain = None;
                    let drained_any = shell.drain_pty_events_and_side_effects(cx);
                    if shell.window_is_active && drained_any {
                        let generation = shell.frame_drain_generation;
                        shell.active_frame_drain = Some((generation, Instant::now()));
                        Some(generation)
                    } else {
                        None
                    }
                });
                let Ok(frame_to_arm) = step else {
                    break;
                };
                if let Some(generation) = frame_to_arm {
                    let frame_entity = this.clone();
                    let frame_wakeup = pty_wakeup_for_task.clone();
                    if let Err(err) = window_handle.update(cx, |_root, window, _cx| {
                        arm_next_frame_drain(window, frame_entity, frame_wakeup, generation);
                    }) {
                        eprintln!("owo-mux failed to arm next-frame PTY drain: {err}");
                        let _ = this.update(cx, |shell, _cx| {
                            if shell
                                .active_frame_drain
                                .is_some_and(|(active_gen, _)| active_gen == generation)
                            {
                                shell.active_frame_drain = None;
                            }
                        });
                    }
                } else if pty_wakeup_for_task.is_pending() {
                    // Yield between occluded/background PTY burst drains so AppKit and `control.sock` stay responsive.
                    cx.background_executor()
                        .timer(OCCLUDED_BURST_COALESCE_INTERVAL)
                        .await;
                }
            }
        });

        let control_wakeup_task = cx.spawn(async move |this, cx| {
            loop {
                control_wakeup_rx.wait().await;
                let keep_running = this.update(cx, |shell, cx| {
                    shell.ui_heartbeat.record_now();
                    if shell.drain_control_commands(cx) {
                        cx.notify();
                    }
                });
                if keep_running.is_err() {
                    break;
                }
            }
        });

        let (control_rx, control_listener, control_error) = start_control_socket_listener(
            &options,
            Arc::clone(&ui_heartbeat),
            runtime.session_backend().active_pty_pids_provider(),
            control_wakeup_signal,
        );
        if let Some(err_msg) = control_error {
            eprintln!("owo-mux control socket startup error: {err_msg}");
            if last_error.is_none() {
                last_error = Some(err_msg);
            }
        }

        let mut artifact_panel = ArtifactPanelHost::new();
        artifact_panel.set_visible(runtime.controller().is_panel_visible(PanelSlot::Artifact));
        let mut artifact_preview_host = ArtifactPanelHost::new();
        artifact_preview_host.set_visible(false);
        let tickets_was_visible = runtime.controller().is_panel_visible(PanelSlot::Tickets);
        let artifacts_was_visible = runtime.controller().is_panel_visible(PanelSlot::Artifact);
        let mut ambient_sliver = AmbientSliverHost::new(initial_ambient_state, window_is_active);
        if let Some(spec) = startup_custom_ambient {
            ambient_sliver.set_custom_ambient(spec);
        }

        let (power_env_wakeup_signal, power_env_wakeup_rx) = wakeup_channel();
        let power_env_wakeup_task = cx.spawn(async move |this, cx| {
            loop {
                power_env_wakeup_rx.wait().await;
                let keep_running = this.update(cx, |shell, cx| {
                    if shell.keep_alive.is_enabled() {
                        shell.trigger_keep_alive_environment_probe(cx);
                    }
                });
                if keep_running.is_err() {
                    break;
                }
            }
        });

        let weak_shell = cx.entity().downgrade();
        let sidebar_view = cx.new(|_| SidebarPanelView {
            shell: weak_shell.clone(),
        });
        let terminal_view = cx.new(|_| TerminalPanelView {
            shell: weak_shell.clone(),
        });
        let ambient_view = cx.new(|_| AmbientPanelView {
            shell: weak_shell.clone(),
        });
        let right_drawer_view = cx.new(|_| RightDrawerPanelView {
            shell: weak_shell.clone(),
        });
        let status_bar_view = cx.new(|_| StatusBarPanelView { shell: weak_shell });
        let self_notify_subscription = cx.observe_self(|shell, cx| {
            if shell.pending_scoped_shell_notify {
                shell.pending_scoped_shell_notify = false;
                return;
            }
            shell.notify_all_cached_panels(cx);
        });
        let terminal_focus_subscription = cx.on_focus(&focus_handle, window, |shell, _, cx| {
            shell.terminal_is_focused = true;
            let now_ms = shell.elapsed_ms();
            shell.reset_cursor_blink_solid(now_ms);
            shell.reschedule_deadline_timer(cx);
            shell.notify_panels(PanelDirtyMask::TERMINAL, cx);
        });
        let terminal_blur_subscription = cx.on_blur(&focus_handle, window, |shell, _, cx| {
            shell.terminal_is_focused = false;
            shell.cursor_blink_next_toggle_ms = None;
            shell.cursor_blink_visible = true;
            shell.mouse_hidden_while_typing = false;
            shell.hovered_terminal_link = None;
            shell.last_terminal_pointer_position = None;
            shell.reschedule_deadline_timer(cx);
            shell.notify_panels(PanelDirtyMask::TERMINAL, cx);
        });

        let mut shell = Self {
            runtime,
            buddies,
            window_is_active,
            keep_alive,
            keep_alive_enabled_since,
            keep_alive_error,
            power_env_observer: None,
            power_env_wakeup_signal,
            _power_env_wakeup_task: power_env_wakeup_task,
            power_probe_fallback_next_ms: None,
            power_probe_in_flight: false,
            power_probe_requeue: false,
            sidebar_view,
            terminal_view,
            ambient_view,
            right_drawer_view,
            status_bar_view,
            pending_scoped_shell_notify: false,
            _self_notify_subscription: self_notify_subscription,
            _terminal_focus_subscription: terminal_focus_subscription,
            _terminal_blur_subscription: terminal_blur_subscription,
            focus_handle,
            cached_snapshot: None,
            snapshot_dirty: true,
            cached_cell_width: None,
            terminal_is_focused: true,
            cursor_blink_visible: true,
            cursor_blink_next_toggle_ms: None,
            sidebar_breathing_next_ms: None,
            mouse_hidden_while_typing: false,
            shaped_row_cache: Rc::new(RefCell::new(ShapedRowCache::new())),
            terminal_selection: TerminalSelectionState::new(INITIAL_CELL_WIDTH_PX as f32),
            last_terminal_pointer_position: None,
            hovered_terminal_link: None,
            sidebar_rename: None,
            sidebar_mode,
            sidebar_context_menu: None,
            buddy_picker: None,
            easter_egg_clicks: EasterEggClickTracker::new(),
            sidebar_drag: None,
            sidebar_item_spans: Rc::new(RefCell::new(Vec::new())),
            sessions_state_path,
            session_history_path,
            session_history,
            session_history_persist_enabled,
            pending_remote_sessions,
            live_saved_session_slots,
            user_reordered_sessions: false,
            pruned_remote_hosts: HashSet::new(),
            dismissed_remote_panes,
            saved_remote_roster_hosts,
            unadopted_remote_panes: Vec::new(),
            startup_fallback_shell_pending,
            user_switched_session: false,
            persisted_on_shutdown: false,
            persistence_worker: PersistenceWorker::new(),
            terminal_bridge,
            last_sessions_cwd_hash,
            sessions_cwd_dirty_since_ms: None,
            scroll_pixel_remainder: 0.0,
            next_session_label_number,
            artifact_panel,
            artifact_preview_host,
            artifact_snapshotter: OffscreenArtifactSnapshotter::new(),
            artifact_snapshot_cache: ArtifactSnapshotCache::default(),
            artifact_hover_preview: ArtifactHoverPreviewState::new(),
            artifact_preview_timer_task: None,
            artifact_preview_snapshot_task: None,
            ambient_sliver,
            ambient_state_path,
            settings_path,
            host_config_path,
            app_settings,
            assets,
            custom_palette_id,
            custom_buddy_characters,
            local_buddy_packs,
            remote_artifact_cache: None,
            cached_remote_artifacts: HashMap::new(),
            remote_artifact_fetch: RemoteArtifactFetchTracker::new(),
            right_drawer_resize: RightPanelResizeState::new(),
            last_error,
            last_toasted_error: None,
            toasts: ToastCenter::new(),
            bell_player: AppBellPlayer::live(),
            tickets,
            tickets_was_visible,
            artifacts_was_visible,
            artifact_probe_task: None,
            artifact_probe_generation: 0,
            in_flight_artifact_probe_session: None,
            remote_host_configs,
            last_active_session_cwd: None,
            theme_preset,
            theme_colors,
            registered_wasm_panels: BTreeMap::new(),
            active_wasm_panel_id: None,
            active_context_override: None,
            in_flight_dispatches: HashSet::new(),
            in_flight_coordinated_dispatches: HashSet::new(),
            next_file_drop_sequence: INITIAL_FILE_DROP_SEQUENCE,
            in_flight_remote_drops: BTreeMap::new(),
            pending_terminal_focus: false,
            window_handle,
            main_window_id,
            settings_slot,
            settings_window_id,
            requested_settings_tab: None,
            ui_heartbeat,
            control_rx,
            _control_listener: control_listener,
            started_at: Instant::now(),
            _activation_subscription: activation_subscription,
            pty_wakeup_signal,
            frame_drain_generation: 0,
            active_frame_drain: None,
            pty_drain_pending_for_frame: false,
            scheduled_deadline_ms: None,
            _pty_wakeup_task: pty_wakeup_task,
            _control_wakeup_task: control_wakeup_task,
            deadline_timer_task: None,
            hot_reload_task: None,
            command_palette: None,
            session_tracker: None,
            kanban_modal: ZoomModalState::Closed,
            ticket_detail_modal: TicketDetailModalState::default(),
            close_confirm_modal: None,
            system_monitor: None,
            system_monitor_poll_task: None,
            system_monitor_generation: 0,
            status_bar_usage_by_host: BTreeMap::new(),
            last_system_metrics_by_host: BTreeMap::new(),
            status_bar_agy_context_by_session: HashMap::new(),
            status_bar_usage_poll_task: None,
            status_bar_usage_poll_host_id: None,
            status_bar_usage_poll_generation: 0,
            manual_refresh_task: None,
            manual_refresh_generation: 0,
            file_index_cache: FileIndexCache::new(),
            in_flight_file_index_key: None,
            file_index_task: None,
            sim_mode: false,
            #[cfg(any(test, feature = "sim-harness"))]
            sim_system_metrics: BTreeMap::new(),
            #[cfg(any(test, feature = "sim-harness"))]
            sim_epoch_ms: 0,
            #[cfg(any(test, feature = "sim-harness"))]
            _sim_artifact_temp_dir: None,
            speak_installed: {
                let home = std::env::var("HOME").ok().map(PathBuf::from);
                let current_exe = std::env::current_exe().ok();
                detect_owo_speak_installed(
                    home.as_deref(),
                    current_exe.as_deref(),
                    bridges_config.speak_socket_path.as_deref(),
                )
            },
            addons_state: {
                let home = std::env::var("HOME").ok().map(PathBuf::from);
                let current_exe = std::env::current_exe().ok();
                let mut state = AddonLifecycleState::default();
                state.refresh_installed_statuses(
                    home.as_deref(),
                    current_exe.as_deref(),
                    bridges_config.speak_socket_path.as_deref(),
                );
                state
            },
            addon_lifecycle_tasks: [None, None, None, None],
            bridges_config,
            transcripts_panel: TranscriptsPanelState::default(),
            speak_fetch_task: None,
            speak_fetch_in_flight: false,
            speak_last_fingerprint: None,
            speak_last_fingerprint_check_ms: None,
            speak_last_full_poll_ms: None,
            speak_last_install_probe_ms: Some(0),
        };
        if shell.keep_alive.is_enabled() {
            shell.sync_keep_alive_power_observer();
            shell.trigger_keep_alive_environment_probe(cx);
        }
        let startup_ms = shell.elapsed_ms();
        shell.sync_last_error_toast(startup_ms);
        shell.sync_terminal_bridge(startup_ms);
        shell.sync_status_bar_usage_poll_task(cx);
        if shell.should_probe_speak_bridge() {
            shell.refresh_speak_transcripts_inner(false, false, cx);
        }
        shell.reschedule_deadline_timer(cx);
        shell.pty_wakeup_signal.signal();
        shell.refresh_tickets(cx);
        shell
    }

    /// Initializes a deterministic, zero-side-effect simulated `CockpitShell` from `fixture` (`PROG-045`).
    ///
    /// Disables all `$HOME` persistence paths, uses `AssetRegistry::in_memory()`, skips live PTY,
    /// SSH, GitHub, IOKit, AppKit bell, and background poller side effects (`sim_mode = true`),
    /// locks the Ambient bar at `fixture.ambient_phase_ms`, and seeds all UI panels from `fixture`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn new_simulated(
        fixture: SimFixture,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Self, CoreError> {
        let prepared = Self::prepare_simulated_parts(fixture)?;
        Ok(Self::from_prepared_simulated_parts(prepared, window, cx))
    }

    /// Fallibly prepares all simulated runtime/settings state and mounts `Entity<CockpitShell>` infallibly inside `cx.new` (`RULE-025`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn new_simulated_entity(
        fixture: SimFixture,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, CoreError> {
        let prepared = Self::prepare_simulated_parts(fixture)?;
        Ok(cx.new(|cx| Self::from_prepared_simulated_parts(prepared, window, cx)))
    }

    /// Executes every fallible simulated setup step prior to GPUI entity construction (`RULE-025`, `RULE-027`).
    #[cfg(any(test, feature = "sim-harness"))]
    fn prepare_simulated_parts(fixture: SimFixture) -> Result<PreparedSimulatedShell, CoreError> {
        let initial_size = TerminalSize::new_clamped(
            INITIAL_TERMINAL_COLS,
            INITIAL_TERMINAL_ROWS,
            INITIAL_CELL_WIDTH_PX,
            INITIAL_CELL_HEIGHT_PX,
        );

        let BuiltSimRuntime {
            mut runtime,
            session_ids,
        } = fixture.build_runtime(initial_size)?;

        match fixture.right_drawer_tab {
            Some(tab) => {
                runtime.select_right_drawer_tab(tab)?;
            }
            None => {
                let _ = runtime.set_panel_visible(PanelSlot::Tickets, false);
                let _ = runtime.set_panel_visible(PanelSlot::Artifact, false);
            }
        }

        let mut buddies = BuddiesSliverState::new();
        let mut app_settings = fixture.app_settings.clone();
        app_settings.theme_preset = fixture.theme_preset;
        app_settings.keep_alive_enabled = fixture.keep_alive_enabled;
        sync_app_settings_terminal_font_size(&mut app_settings);
        let (theme_preset, theme_colors) =
            apply_startup_app_settings(&mut runtime, &mut buddies.controller, &app_settings)?;

        let mut tickets_config = TicketsConfig::default();
        tickets_config
            .watched_repos
            .push(fixture.tickets_repo.clone());
        let mut tickets = TicketsPanelState::new(tickets_config, None);
        tickets.current_repo = Some(fixture.tickets_repo.clone());
        tickets.discovered_repos.insert(fixture.tickets_repo.clone());
        tickets.records = fixture.tickets.clone();
        tickets.record_repo_synced(&fixture.tickets_repo, fixture.now_ms);
        tickets.rebuild_grouped(runtime.controller());

        let mut keep_alive = KeepAliveController::new(AppPowerAssertion::sim(
            fixture.power_environment,
        ));
        if fixture.keep_alive_enabled {
            let _ = keep_alive.enable()?;
            let _ = keep_alive.apply_probed_environment(fixture.power_environment);
        }
        let keep_alive_enabled_since = keep_alive.is_enabled().then(Instant::now);

        let now_instant = Instant::now();
        let status_bar_usage_by_host: BTreeMap<HostId, CachedHostUsage> = fixture
            .system_metrics
            .iter()
            .map(|(host_id, snapshot)| {
                (
                    host_id.clone(),
                    CachedHostUsage::from_collected(
                        snapshot.agent_usage.clone(),
                        snapshot.collected_at_epoch_secs,
                        now_instant,
                    ),
                )
            })
            .collect();

        let mut artifact_panel = ArtifactPanelHost::new();
        artifact_panel.set_visible(runtime.controller().is_panel_visible(PanelSlot::Artifact));
        let mut artifact_preview_host = ArtifactPanelHost::new();
        artifact_preview_host.set_visible(false);
        let tickets_was_visible = runtime.controller().is_panel_visible(PanelSlot::Tickets);
        let artifacts_was_visible = runtime.controller().is_panel_visible(PanelSlot::Artifact);

        let mut ambient_sliver = AmbientSliverHost::new(
            AmbientSliverState::new(fixture.ambient_visible, fixture.ambient_preset),
            true,
        );
        ambient_sliver.set_fixed_phase_ms(fixture.ambient_phase_ms);

        let last_sessions_cwd_hash = compute_sessions_cwd_hash(runtime.controller());
        let next_session_label_number = (session_ids.len() as u64).saturating_add(1);
        let session_history = SessionHistory::from_entries(fixture.session_history.clone());
        let artifact_temp_dir = fixture.artifact_temp_dir();

        Ok(PreparedSimulatedShell {
            runtime,
            buddies,
            app_settings,
            theme_preset,
            theme_colors,
            tickets,
            tickets_was_visible,
            artifacts_was_visible,
            keep_alive,
            keep_alive_enabled_since,
            status_bar_usage_by_host,
            artifact_panel,
            artifact_preview_host,
            ambient_sliver,
            sidebar_mode: fixture.sidebar_mode,
            last_sessions_cwd_hash,
            next_session_label_number,
            session_history,
            sim_system_metrics: fixture.system_metrics,
            sim_epoch_ms: u64::try_from(fixture.epoch_secs)
                .unwrap_or(0)
                .saturating_mul(1_000),
            artifact_temp_dir,
        })
    }

    /// Infallibly attaches GPUI focus handles, child panel entities, and subscriptions to `PreparedSimulatedShell`.
    #[cfg(any(test, feature = "sim-harness"))]
    fn from_prepared_simulated_parts(
        prepared: PreparedSimulatedShell,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let PreparedSimulatedShell {
            runtime,
            buddies,
            app_settings,
            theme_preset,
            theme_colors,
            tickets,
            tickets_was_visible,
            artifacts_was_visible,
            keep_alive,
            keep_alive_enabled_since,
            status_bar_usage_by_host,
            artifact_panel,
            artifact_preview_host,
            ambient_sliver,
            sidebar_mode,
            last_sessions_cwd_hash,
            next_session_label_number,
            session_history,
            sim_system_metrics,
            sim_epoch_ms,
            artifact_temp_dir,
        } = prepared;
        let main_window_id = macos_window::cg_window_id_from_window(window);

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);
        let window_handle = window.window_handle();
        let ui_heartbeat = Arc::new(UiHeartbeat::new_now());
        let (pty_wakeup_signal, _pty_wakeup_rx) = wakeup_channel();
        let (power_env_wakeup_signal, _power_env_wakeup_rx) = wakeup_channel();

        let activation_subscription = cx.observe_window_activation(window, |shell, window, cx| {
            shell.window_is_active = window.is_window_active();
            cx.notify();
        });

        let weak_shell = cx.entity().downgrade();
        let sidebar_view = cx.new(|_| SidebarPanelView {
            shell: weak_shell.clone(),
        });
        let terminal_view = cx.new(|_| TerminalPanelView {
            shell: weak_shell.clone(),
        });
        let ambient_view = cx.new(|_| AmbientPanelView {
            shell: weak_shell.clone(),
        });
        let right_drawer_view = cx.new(|_| RightDrawerPanelView {
            shell: weak_shell.clone(),
        });
        let status_bar_view = cx.new(|_| StatusBarPanelView { shell: weak_shell });
        let self_notify_subscription = cx.observe_self(|shell, cx| {
            if shell.pending_scoped_shell_notify {
                shell.pending_scoped_shell_notify = false;
                return;
            }
            shell.notify_all_cached_panels(cx);
        });
        let terminal_focus_subscription = cx.on_focus(&focus_handle, window, |shell, _, cx| {
            shell.terminal_is_focused = true;
            let now_ms = shell.elapsed_ms();
            shell.reset_cursor_blink_solid(now_ms);
            shell.reschedule_deadline_timer(cx);
            shell.notify_panels(PanelDirtyMask::TERMINAL, cx);
        });
        let terminal_blur_subscription = cx.on_blur(&focus_handle, window, |shell, _, cx| {
            shell.terminal_is_focused = false;
            shell.cursor_blink_next_toggle_ms = None;
            shell.cursor_blink_visible = true;
            shell.mouse_hidden_while_typing = false;
            shell.hovered_terminal_link = None;
            shell.last_terminal_pointer_position = None;
            shell.reschedule_deadline_timer(cx);
            shell.notify_panels(PanelDirtyMask::TERMINAL, cx);
        });

        Self {
            runtime,
            buddies,
            window_is_active: true,
            keep_alive,
            keep_alive_enabled_since,
            keep_alive_error: None,
            power_env_observer: None,
            power_env_wakeup_signal,
            _power_env_wakeup_task: Task::ready(()),
            power_probe_fallback_next_ms: None,
            power_probe_in_flight: false,
            power_probe_requeue: false,
            sidebar_view,
            terminal_view,
            ambient_view,
            right_drawer_view,
            status_bar_view,
            pending_scoped_shell_notify: false,
            _self_notify_subscription: self_notify_subscription,
            _terminal_focus_subscription: terminal_focus_subscription,
            _terminal_blur_subscription: terminal_blur_subscription,
            focus_handle,
            cached_snapshot: None,
            snapshot_dirty: true,
            cached_cell_width: None,
            terminal_is_focused: true,
            cursor_blink_visible: true,
            cursor_blink_next_toggle_ms: None,
            sidebar_breathing_next_ms: None,
            mouse_hidden_while_typing: false,
            shaped_row_cache: Rc::new(RefCell::new(ShapedRowCache::new())),
            terminal_selection: TerminalSelectionState::new(INITIAL_CELL_WIDTH_PX as f32),
            last_terminal_pointer_position: None,
            hovered_terminal_link: None,
            sidebar_rename: None,
            sidebar_mode,
            sidebar_context_menu: None,
            buddy_picker: None,
            easter_egg_clicks: EasterEggClickTracker::new(),
            sidebar_drag: None,
            sidebar_item_spans: Rc::new(RefCell::new(Vec::new())),
            sessions_state_path: None,
            session_history_path: None,
            session_history,
            session_history_persist_enabled: false,
            pending_remote_sessions: Vec::new(),
            live_saved_session_slots: HashMap::new(),
            user_reordered_sessions: false,
            pruned_remote_hosts: HashSet::new(),
            dismissed_remote_panes: BTreeMap::new(),
            saved_remote_roster_hosts: HashSet::new(),
            unadopted_remote_panes: Vec::new(),
            startup_fallback_shell_pending: false,
            user_switched_session: false,
            persisted_on_shutdown: true,
            persistence_worker: PersistenceWorker::new(),
            terminal_bridge: None,
            last_sessions_cwd_hash,
            sessions_cwd_dirty_since_ms: None,
            scroll_pixel_remainder: 0.0,
            next_session_label_number,
            artifact_panel,
            artifact_preview_host,
            artifact_snapshotter: OffscreenArtifactSnapshotter::new(),
            artifact_snapshot_cache: ArtifactSnapshotCache::default(),
            artifact_hover_preview: ArtifactHoverPreviewState::new(),
            artifact_preview_timer_task: None,
            artifact_preview_snapshot_task: None,
            ambient_sliver,
            ambient_state_path: None,
            settings_path: None,
            host_config_path: None,
            app_settings,
            assets: AssetRegistry::in_memory(),
            custom_palette_id: None,
            custom_buddy_characters: BTreeMap::new(),
            local_buddy_packs: Vec::new(),
            remote_artifact_cache: None,
            cached_remote_artifacts: HashMap::new(),
            remote_artifact_fetch: RemoteArtifactFetchTracker::new(),
            right_drawer_resize: RightPanelResizeState::new(),
            last_error: None,
            last_toasted_error: None,
            toasts: ToastCenter::new(),
            bell_player: AppBellPlayer::sim(),
            tickets,
            tickets_was_visible,
            artifacts_was_visible,
            artifact_probe_task: None,
            artifact_probe_generation: 0,
            in_flight_artifact_probe_session: None,
            remote_host_configs: HashMap::new(),
            last_active_session_cwd: None,
            theme_preset,
            theme_colors,
            registered_wasm_panels: BTreeMap::new(),
            active_wasm_panel_id: None,
            active_context_override: None,
            in_flight_dispatches: HashSet::new(),
            in_flight_coordinated_dispatches: HashSet::new(),
            next_file_drop_sequence: INITIAL_FILE_DROP_SEQUENCE,
            in_flight_remote_drops: BTreeMap::new(),
            pending_terminal_focus: false,
            window_handle,
            main_window_id,
            settings_slot: Rc::new(Cell::new(None)),
            settings_window_id: Rc::new(Cell::new(None)),
            requested_settings_tab: None,
            ui_heartbeat,
            control_rx: None,
            _control_listener: None,
            started_at: Instant::now(),
            _activation_subscription: activation_subscription,
            pty_wakeup_signal,
            frame_drain_generation: 0,
            active_frame_drain: None,
            pty_drain_pending_for_frame: false,
            scheduled_deadline_ms: None,
            _pty_wakeup_task: Task::ready(()),
            _control_wakeup_task: Task::ready(()),
            deadline_timer_task: None,
            hot_reload_task: None,
            command_palette: None,
            session_tracker: None,
            kanban_modal: ZoomModalState::Closed,
            ticket_detail_modal: TicketDetailModalState::default(),
            close_confirm_modal: None,
            system_monitor: None,
            system_monitor_poll_task: None,
            system_monitor_generation: 0,
            status_bar_usage_by_host,
            last_system_metrics_by_host: sim_system_metrics.clone(),
            status_bar_agy_context_by_session: HashMap::new(),
            status_bar_usage_poll_task: None,
            status_bar_usage_poll_host_id: None,
            status_bar_usage_poll_generation: 0,
            manual_refresh_task: None,
            manual_refresh_generation: 0,
            file_index_cache: FileIndexCache::new(),
            in_flight_file_index_key: None,
            file_index_task: None,
            sim_mode: true,
            sim_system_metrics,
            sim_epoch_ms,
            _sim_artifact_temp_dir: artifact_temp_dir,
            bridges_config: BridgesConfig::default(),
            speak_installed: false,
            addons_state: AddonLifecycleState::default(),
            addon_lifecycle_tasks: [None, None, None, None],
            transcripts_panel: TranscriptsPanelState::default(),
            speak_fetch_task: None,
            speak_fetch_in_flight: false,
            speak_last_fingerprint: None,
            speak_last_fingerprint_check_ms: None,
            speak_last_full_poll_ms: None,
            speak_last_install_probe_ms: None,
        }
    }

    /// Returns `true` when this shell was booted in build-time `sim-harness` simulation mode.
    #[cfg(any(test, feature = "sim-harness"))]
    pub const fn sim_is_simulated(&self) -> bool {
        self.sim_mode
    }

    /// Drives any synchronous `UiNavigationTarget` directly in-process and returns the resulting `UiStateSnapshot`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_navigate_ui(
        &mut self,
        target: UiNavigationTarget,
        cx: &mut Context<Self>,
    ) -> Result<UiStateSnapshot, ControlError> {
        let (result, _) = self.execute_sync_navigate_ui(target, cx);
        result?;
        Ok(self.ui_state_snapshot(cx))
    }

    /// Returns the live `UiStateSnapshot` for in-process visual test assertions.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_ui_state(&self, cx: &App) -> UiStateSnapshot {
        self.ui_state_snapshot(cx)
    }

    /// Switches the active `ThemePreset` in-process without disk persistence.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_set_theme(&mut self, preset: ThemePreset, cx: &mut Context<Self>) {
        self.set_theme_preset(preset, cx);
    }

    /// Toggles visibility of a built-in `PanelSlot` in-process for visual state matrix capture.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_toggle_panel(
        &mut self,
        slot: PanelSlot,
        cx: &mut Context<Self>,
    ) -> Result<bool, CoreError> {
        let visible = self.runtime.toggle_panel(slot)?;
        self.sync_right_drawer_side_effects(cx);
        cx.notify();
        Ok(visible)
    }

    /// Focuses `session_id` in-process and invalidates the cached terminal snapshot.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_focus_session(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        self.runtime.focus_session(session_id)?;
        self.cached_snapshot = None;
        self.snapshot_dirty = true;
        cx.notify();
        Ok(())
    }

    /// Returns the ordered list of live `SessionId`s currently hosted by this simulated shell.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_session_ids(&self) -> Vec<SessionId> {
        self.runtime
            .controller()
            .sessions()
            .iter()
            .map(|session| session.id)
            .collect()
    }

    /// Returns the ordered list of seeded `TicketId`s currently loaded in `TicketsPanelState`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_ticket_ids(&self) -> Vec<TicketId> {
        self.tickets
            .records
            .iter()
            .map(|record| record.id.clone())
            .collect()
    }

    /// Returns all discovered artifacts across simulated Sessions in newest-first order.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_discovered_artifacts(&self) -> Vec<DiscoveredArtifact> {
        self.runtime.all_discovered_artifacts()
    }

    /// Returns the fixed Ambient bar animation clock in milliseconds.
    #[cfg(any(test, feature = "sim-harness"))]
    pub const fn sim_ambient_phase_ms(&self) -> u64 {
        self.ambient_sliver.phase_ms()
    }

    /// Triggers the bottom Artifact hover preview for the active Session's discovered artifact titled `title` (`#252`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_activate_artifact_preview(
        &mut self,
        title: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let item = self
            .runtime
            .active_session_artifacts()
            .iter()
            .find(|artifact| artifact.title == title)
            .cloned()
            .ok_or_else(|| format!("active session has no discovered artifact titled `{title}`"))?;
        if let Some(generation) = self.artifact_hover_preview.begin_hover(item.clone()) {
            let _ = self
                .artifact_hover_preview
                .activate_debounced_hover(generation);
        }
        self.activate_debounced_artifact_preview(item, cx);
        Ok(())
    }

    /// Returns the current bottom Artifact hover preview lifecycle state for headless visual tests (`#252`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_artifact_preview_state(&self) -> SimArtifactPreviewState {
        match self
            .artifact_hover_preview
            .active_preview()
            .map(|preview| &preview.status)
        {
            None => SimArtifactPreviewState::Idle,
            Some(ArtifactPreviewStatus::Loading) => SimArtifactPreviewState::Loading,
            Some(ArtifactPreviewStatus::Ready(_)) => SimArtifactPreviewState::Ready,
            Some(ArtifactPreviewStatus::Error(message)) => {
                SimArtifactPreviewState::Error(message.clone())
            }
        }
    }

    /// Applies a partial `TerminalSettingsUpdate` live in-process without disk persistence (`#263`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_apply_terminal_settings(
        &mut self,
        update: TerminalSettingsUpdate,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.apply_terminal_settings_update(update, cx)
    }

    /// Switches the active built-in Ambient bar preset in-process without disk persistence (`#263`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_set_ambient_preset(&mut self, preset: AmbientPreset, cx: &mut Context<Self>) {
        self.set_ambient_preset(preset, cx);
    }

    /// Populates simulated `OwO Speak` status, dictations/meetings, and Sentinel Snippets with `speak_installed = true` (`#286`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_load_speak_fixture(
        &mut self,
        status: SpeakStatus,
        transcripts: Vec<SpeakTranscriptSummary>,
        snippets: Vec<SpeakSnippet>,
        cx: &mut Context<Self>,
    ) {
        self.speak_installed = true;
        self.addons_state.set_installed(OwOAddonId::Speak, true);
        self.transcripts_panel.loading = false;
        self.transcripts_panel.status = Some(status);
        self.transcripts_panel.transcripts = transcripts;
        self.transcripts_panel.snippets = snippets;
        self.transcripts_panel.selected_detail = None;
        self.transcripts_panel.unavailable_message = None;
        self.transcripts_panel.security_error = None;
        self.transcripts_panel.filter_tab = SpeakFilterTab::All;
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        cx.notify();
    }

    /// Notifies all 5 cached child panel entities without re-notifying `CockpitShell`.
    fn notify_all_cached_panels(&self, cx: &mut Context<Self>) {
        self.sidebar_view.update(cx, |_, cx| cx.notify());
        self.terminal_view.update(cx, |_, cx| cx.notify());
        self.ambient_view.update(cx, |_, cx| cx.notify());
        self.right_drawer_view.update(cx, |_, cx| cx.notify());
        self.status_bar_view.update(cx, |_, cx| cx.notify());
    }

    /// Notifies strictly the cached child panel entities (and optionally `CockpitShell` overlays) named in `mask`.
    fn notify_panels(&mut self, mask: PanelDirtyMask, cx: &mut Context<Self>) {
        if mask.is_empty() {
            return;
        }
        if mask.contains(PanelDirtyMask::SIDEBAR) {
            self.sidebar_view.update(cx, |_, cx| cx.notify());
        }
        if mask.contains(PanelDirtyMask::TERMINAL) {
            self.terminal_view.update(cx, |_, cx| cx.notify());
        }
        if mask.contains(PanelDirtyMask::AMBIENT) {
            self.ambient_view.update(cx, |_, cx| cx.notify());
        }
        if mask.contains(PanelDirtyMask::RIGHT_DRAWER) {
            self.right_drawer_view.update(cx, |_, cx| cx.notify());
        }
        if mask.contains(PanelDirtyMask::STATUS_BAR) {
            self.status_bar_view.update(cx, |_, cx| cx.notify());
        }
        if mask.contains(PanelDirtyMask::SHELL_CHROME) {
            self.pending_scoped_shell_notify = true;
            cx.notify();
        }
    }

    /// Starts or tears down `MacOsPowerEnvironmentObserver` to match `keep_alive.is_enabled()`,
    /// logging and activating a slow fallback poll interval only if OS registration fails (`RULE-025`).
    fn sync_keep_alive_power_observer(&mut self) {
        if self.sim_mode {
            return;
        }
        if self.keep_alive.is_enabled() {
            if self.power_env_observer.is_none() {
                match MacOsPowerEnvironmentObserver::register(self.power_env_wakeup_signal.clone())
                {
                    Ok(observer) => {
                        self.power_env_observer = Some(observer);
                        self.power_probe_fallback_next_ms = None;
                    }
                    Err(err) => {
                        eprintln!(
                            "owo-mux failed to register event-driven macOS power/display observer ({err}); falling back to {} ms polling",
                            POWER_ENV_FALLBACK_POLL_INTERVAL_MS
                        );
                        self.power_probe_fallback_next_ms = Some(
                            self.elapsed_ms()
                                .saturating_add(POWER_ENV_FALLBACK_POLL_INTERVAL_MS),
                        );
                    }
                }
            }
        } else {
            self.power_env_observer = None;
            self.power_probe_fallback_next_ms = None;
            self.power_probe_requeue = false;
        }
    }

    /// Pumps runtime/remote events, debounced session saves, OSC 52 clipboard writes, and active repo sync, returning the minimal `PanelDirtyMask` (`RULE-027`).
    fn pump_runtime_and_side_effects(
        &mut self,
        now_ms: u64,
        cx: &mut Context<Self>,
    ) -> PanelDirtyMask {
        let mut inputs = FrameDirtyInputs {
            tickets_modal_visible: self.kanban_modal.is_visible()
                || self.ticket_detail_modal.is_visible(),
            ..Default::default()
        };
        if self.runtime.is_active_artifact_viewport_scan_due(now_ms) {
            self.cached_snapshot = None;
            self.snapshot_dirty = true;
        }
        match self.poll_and_adopt_remote_events(now_ms) {
            Ok(outcome) => {
                if outcome.active_terminal_dirty {
                    self.snapshot_dirty = true;
                    inputs.active_terminal_dirty = true;
                }
                if outcome.chrome_dirty {
                    inputs.chrome_dirty = true;
                }
                if outcome.needs_ui_repaint() {
                    self.check_sessions_cwd_dirty(now_ms);
                }
            }
            Err(err) => {
                self.snapshot_dirty = true;
                self.last_error = Some(err.to_string());
                inputs.error_changed = true;
                self.check_sessions_cwd_dirty(now_ms);
            }
        }

        self.flush_debounced_sessions_if_due(now_ms);

        if let Some(clipboard_text) = self.runtime.take_pending_clipboard_write() {
            cx.write_to_clipboard(ClipboardItem::new_string(clipboard_text));
        }

        if self.sync_active_session_repo_if_cwd_changed(cx) {
            inputs.repo_sync_changed = true;
        }

        if self.toasts.sync_session_attention_transitions(
            self.runtime.controller().sessions(),
            &self.app_settings.notifications,
            now_ms,
            &mut self.bell_player,
        ) {
            inputs.toast_changed = true;
        }
        if self.sync_last_error_toast(now_ms) {
            inputs.toast_changed = true;
        }
        self.sync_terminal_bridge(now_ms);

        route_panel_dirty_mask(inputs)
    }

    /// Drains live PTY/tmux output, clipboard writes, repo sync, and debounced session saves in one coalesced pass.
    fn drain_pty_events_and_side_effects(&mut self, cx: &mut Context<Self>) -> bool {
        let now_ms = self.elapsed_ms();
        let dirty_mask = self.pump_runtime_and_side_effects(now_ms, cx);
        self.reschedule_deadline_timer_if_sooner(cx);
        if !dirty_mask.is_empty() {
            self.notify_panels(dirty_mask, cx);
            true
        } else {
            false
        }
    }

    /// Returns `true` while the right-hand drawer is open on the `Tickets` tab or a Tickets zoom modal is visible.
    fn is_tickets_visible(&self) -> bool {
        self.runtime
            .controller()
            .is_panel_visible(PanelSlot::Tickets)
            || self.kanban_modal.is_visible()
            || self.ticket_detail_modal.is_visible()
    }

    /// Returns `true` when an open Tickets modal displays at least one live linked-Session Buddy.
    fn kanban_buddies_visible(&self) -> bool {
        let linked = self.runtime.controller().linked_sessions_by_ticket();
        if linked.is_empty() {
            return false;
        }
        if self.kanban_modal.is_visible() {
            return true;
        }
        self.ticket_detail_modal.is_visible()
            && self
                .ticket_detail_modal
                .ticket_id
                .as_ref()
                .is_some_and(|ticket_id| linked.contains_key(ticket_id))
    }

    /// Returns `true` only when cursor blinking should actively arm `deadline_timer_task` (0 Hz idle when off, unfocused, or hidden).
    fn should_blink_cursor(&self) -> bool {
        should_blink_terminal_cursor(
            self.window_is_active,
            self.terminal_is_focused,
            self.cached_snapshot.as_ref().map(|snap| snap.cursor),
            self.app_settings.terminal.cursor_blink,
        )
    }

    /// Resets the cursor to solid-visible and re-arms the next half-period blink deadline only when blinking is active.
    fn reset_cursor_blink_solid(&mut self, now_ms: u64) -> bool {
        let became_visible = !self.cursor_blink_visible;
        self.cursor_blink_visible = true;
        self.cursor_blink_next_toggle_ms = if self.should_blink_cursor() {
            Some(now_ms.saturating_add(CURSOR_BLINK_HALF_PERIOD_MS))
        } else {
            None
        };
        became_visible
    }

    /// Returns `true` when the Right Context Drawer is completely hidden (`0 px`).
    fn is_right_drawer_hidden(&self) -> bool {
        self.runtime.controller().active_right_drawer_tab().is_none()
    }

    /// Returns `true` when at least one live Session displays a yellow breathing attention outline.
    fn any_session_needs_attention(&self) -> bool {
        self.runtime.controller().sessions().iter().any(|session| {
            !matches!(session.status, SessionStatus::Error)
                && (session.unread_attention
                    || matches!(session.status, SessionStatus::NeedsAttention))
        })
    }

    /// Computes the earliest upcoming monotonic millisecond deadline for Buddy frames, ambient bar frames, sidebar breathing, runtime timers, debounced saves, power probes, Tickets status/auto-refresh, cursor blink, or idle heartbeat.
    fn compute_next_deadline_ms(&self, now_ms: u64) -> u64 {
        let buddy_deadline = self.buddies.next_frame_deadline_ms_with_kanban(
            self.runtime.controller(),
            self.window_is_active,
            self.buddy_picker.as_ref(),
            self.kanban_buddies_visible(),
            now_ms,
        );
        let ambient_deadline = self.ambient_sliver.next_frame_deadline_ms(now_ms);
        let runtime_deadline = self.runtime.next_timer_deadline_ms(now_ms);
        let sessions_flush_deadline = self
            .sessions_cwd_dirty_since_ms
            .map(|since| since.saturating_add(SESSIONS_CWD_SAVE_DEBOUNCE_MS));
        let power_probe_deadline =
            if self.keep_alive.is_enabled() && self.power_env_observer.is_none() {
                self.power_probe_fallback_next_ms
            } else {
                None
            };
        let tickets_deadline = tickets_next_deadline_ms(
            self.window_is_active,
            self.is_tickets_visible(),
            &self.tickets.sync_phase,
            self.tickets.effective_last_synced_at_ms(),
            self.tickets.status_error.is_some(),
            self.tickets.has_watched_repos(),
            now_ms,
        );
        let toast_deadline = self.toasts.next_deadline_ms();
        let base_deadline = compute_next_shell_deadline_ms(
            now_ms,
            buddy_deadline,
            ambient_deadline,
            runtime_deadline,
            sessions_flush_deadline,
            power_probe_deadline,
            tickets_deadline,
            toast_deadline,
        );
        let with_bridge = match self
            .terminal_bridge
            .as_ref()
            .and_then(TerminalBridgeController::next_deadline_ms)
        {
            Some(bridge_deadline) => base_deadline.min(bridge_deadline),
            None => base_deadline,
        };
        let with_speak = if self.sim_mode {
            with_bridge
        } else {
            match speak_next_deadline_ms(
                self.is_speak_tab_active(),
                self.should_probe_speak_bridge(),
                self.speak_fetch_in_flight,
                self.speak_last_fingerprint_check_ms,
                self.speak_last_full_poll_ms,
                self.speak_last_install_probe_ms,
                now_ms,
            ) {
                Some(speak_deadline) => with_bridge.min(speak_deadline),
                None => with_bridge,
            }
        };
        let with_breathing = if self.window_is_active {
            let right_drawer_hidden = self.is_right_drawer_hidden();
            let any_attention = self.any_session_needs_attention();
            let breathing_deadline = if right_drawer_hidden || any_attention {
                self.sidebar_breathing_next_ms.or_else(|| {
                    sidebar_breathing_next_deadline_ms(now_ms, right_drawer_hidden, any_attention)
                })
            } else {
                None
            };
            match breathing_deadline {
                Some(deadline) => with_speak.min(deadline),
                None => with_speak,
            }
        } else {
            with_speak
        };
        if self.should_blink_cursor() {
            let blink_deadline = self
                .cursor_blink_next_toggle_ms
                .unwrap_or_else(|| now_ms.saturating_add(CURSOR_BLINK_HALF_PERIOD_MS));
            with_breathing.min(blink_deadline)
        } else {
            with_breathing
        }
    }

    /// Mirrors aggregated cockpit session state to the optional OwO Terminal hardware bridge (no-op when disabled).
    fn sync_terminal_bridge(&mut self, now_ms: u64) {
        let Some(bridge) = self.terminal_bridge.as_mut() else {
            return;
        };
        let active_phase = self.runtime.active_session_running_phase(now_ms);
        let controller = self.runtime.controller();
        bridge.sync(
            controller.sessions(),
            controller.active_session_id(),
            active_phase,
            now_ms,
        );
    }

    /// Re-arms `deadline_timer_task` only when a newly active timer deadline precedes the currently scheduled wakeup.
    fn reschedule_deadline_timer_if_sooner(&mut self, cx: &mut Context<Self>) {
        let now_ms = self.elapsed_ms();
        let desired_deadline = self.compute_next_deadline_ms(now_ms);
        if self
            .scheduled_deadline_ms
            .is_none_or(|scheduled| desired_deadline < scheduled)
        {
            self.arm_deadline_timer(now_ms, desired_deadline, cx);
        }
    }

    /// Recomputes and arms `deadline_timer_task` for the exact next due deadline.
    fn reschedule_deadline_timer(&mut self, cx: &mut Context<Self>) {
        let now_ms = self.elapsed_ms();
        let desired_deadline = self.compute_next_deadline_ms(now_ms);
        self.arm_deadline_timer(now_ms, desired_deadline, cx);
    }

    /// Spawns a single sleep-until-deadline timer task waking at `target_deadline_ms` without fixed-rate polling.
    fn arm_deadline_timer(&mut self, now_ms: u64, target_deadline_ms: u64, cx: &mut Context<Self>) {
        if self.sim_mode {
            self.scheduled_deadline_ms = None;
            self.deadline_timer_task = None;
            return;
        }
        self.scheduled_deadline_ms = Some(target_deadline_ms);
        let sleep_ms = target_deadline_ms
            .saturating_sub(now_ms)
            .max(MIN_DEADLINE_SLEEP_MS);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(sleep_ms))
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.scheduled_deadline_ms = None;
                shell.run_deadline_tick(cx);
            });
        });
        self.deadline_timer_task = Some(task);
    }

    /// Executes due timer work (Buddy frame boundary, silence/telemetry timers, debounced saves, off-thread power probes, heartbeat) and schedules the next exact deadline.
    fn run_deadline_tick(&mut self, cx: &mut Context<Self>) {
        self.ui_heartbeat.record_now();
        if self
            .active_frame_drain
            .is_some_and(|(_, armed_at)| armed_at.elapsed() >= FRAME_DRAIN_STALE_TIMEOUT)
        {
            self.active_frame_drain = None;
        }
        let now_ms = self.elapsed_ms();
        let mut dirty_mask = self.pump_runtime_and_side_effects(now_ms, cx);

        if self.keep_alive.is_enabled() {
            if self.power_env_observer.is_none()
                && self
                    .power_probe_fallback_next_ms
                    .is_none_or(|deadline| now_ms >= deadline)
            {
                self.trigger_keep_alive_environment_probe(cx);
            }
        } else {
            self.power_probe_fallback_next_ms = None;
        }

        let mut tick_inputs = FrameDirtyInputs {
            buddy_overlay_visible: self.buddy_picker.is_some()
                || self.kanban_modal.is_visible()
                || self.ticket_detail_modal.is_visible(),
            tickets_modal_visible: self.kanban_modal.is_visible()
                || self.ticket_detail_modal.is_visible(),
            ..Default::default()
        };

        if self.buddies.poll_frame_changed_if_visible_with_kanban(
            self.runtime.controller(),
            self.window_is_active,
            self.buddy_picker.as_ref(),
            self.kanban_buddies_visible(),
            now_ms,
        ) {
            tick_inputs.buddy_tick_changed = true;
        }

        if self.ambient_sliver.advance_frame_if_due(now_ms) {
            tick_inputs.ambient_tick_changed = true;
        }

        let breathing_active = self.window_is_active
            && (self.is_right_drawer_hidden() || self.any_session_needs_attention());
        if breathing_active {
            if self
                .sidebar_breathing_next_ms
                .is_none_or(|deadline| now_ms >= deadline)
            {
                self.sidebar_breathing_next_ms =
                    Some(now_ms.saturating_add(crate::theme::BREATHING_FRAME_INTERVAL_MS));
                tick_inputs.sidebar_breathing_tick_changed = true;
            }
        } else {
            self.sidebar_breathing_next_ms = None;
        }

        if self.toasts.prune_expired(now_ms) {
            tick_inputs.toast_changed = true;
        }

        self.tick_speak_live_refresh(now_ms, cx);

        let tickets_visible = self.is_tickets_visible();
        if should_auto_refresh_visible_tickets(
            self.window_is_active,
            tickets_visible,
            &self.tickets.sync_phase,
            self.tickets.effective_last_synced_at_ms(),
            self.tickets.status_error.is_some(),
            self.tickets.has_watched_repos(),
            now_ms,
        ) {
            self.refresh_tickets(cx);
        } else if self.tickets.poll_status_bar_changed_if_visible(
            self.window_is_active,
            tickets_visible,
            now_ms,
        ) {
            tick_inputs.tickets_status_tick_changed = true;
        }

        if self.should_blink_cursor() {
            match self.cursor_blink_next_toggle_ms {
                Some(deadline) if now_ms >= deadline => {
                    self.cursor_blink_visible = !self.cursor_blink_visible;
                    self.cursor_blink_next_toggle_ms =
                        Some(now_ms.saturating_add(CURSOR_BLINK_HALF_PERIOD_MS));
                    dirty_mask = dirty_mask.union(PanelDirtyMask::TERMINAL);
                }
                None => {
                    self.cursor_blink_next_toggle_ms =
                        Some(now_ms.saturating_add(CURSOR_BLINK_HALF_PERIOD_MS));
                }
                Some(_) => {}
            }
        } else {
            self.cursor_blink_next_toggle_ms = None;
            if !self.cursor_blink_visible {
                self.cursor_blink_visible = true;
                dirty_mask = dirty_mask.union(PanelDirtyMask::TERMINAL);
            }
        }

        dirty_mask = dirty_mask.union(route_panel_dirty_mask(tick_inputs));
        if !dirty_mask.is_empty() {
            self.notify_panels(dirty_mask, cx);
        }

        self.reschedule_deadline_timer(cx);
    }

    /// Starts the 350 ms background Artifact hot-reload task ONLY while a headless local Artifact server is active, cancelling it otherwise.
    fn sync_artifact_hot_reload_task(&mut self, cx: &mut Context<Self>) {
        if self.sim_mode {
            self.hot_reload_task = None;
            return;
        }
        let has_local_artifact = self.artifact_panel.hot_reload_handle().is_some();
        if !has_local_artifact {
            self.hot_reload_task = None;
            return;
        }
        if self.hot_reload_task.is_some() {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(ARTIFACT_HOT_RELOAD_INTERVAL)
                    .await;
                let handle =
                    match this.update(cx, |shell, _cx| shell.artifact_panel.hot_reload_handle()) {
                        Ok(Some(handle)) => handle,
                        Ok(None) | Err(_) => break,
                    };
                let poll_outcome =
                    spawn_on_qos_queue(ThreadQosClass::Utility, move || handle.poll_hot_reload())
                        .await;
                let update_result = match poll_outcome {
                    Ok(Some(new_revision)) => this.update(cx, |shell, cx| {
                        shell.artifact_panel.apply_hot_reload(new_revision);
                        shell.notify_panels(
                            route_panel_dirty_mask(FrameDirtyInputs {
                                artifact_reload_changed: true,
                                ..Default::default()
                            }),
                            cx,
                        );
                    }),
                    Ok(None) => Ok(()),
                    Err(err) => this.update(cx, |shell, cx| {
                        shell.artifact_panel.set_error(err.to_string());
                        shell.notify_panels(
                            route_panel_dirty_mask(FrameDirtyInputs {
                                artifact_reload_changed: true,
                                ..Default::default()
                            }),
                            cx,
                        );
                    }),
                };
                if update_result.is_err() {
                    break;
                }
            }
            let _ = this.update(cx, |shell, _cx| {
                shell.hot_reload_task = None;
            });
        });
        self.hot_reload_task = Some(task);
    }

    /// Adopts newly discovered local/remote `tmux` panes in saved order (rolling back on bind failure) and pumps all Session events at `now_ms`.
    fn poll_and_adopt_remote_events(&mut self, now_ms: u64) -> Result<PumpOutcome, CoreError> {
        let active_before = self.runtime.controller().active_session_id();
        let mut outcome = PumpOutcome::default();
        let ReconcileDiscoveredOutcome {
            adopted_any,
            pruned_any,
            adopted_linked_ticket,
            spawned_fallback_shell,
            mut first_error,
            restored_custom_buddies,
        } = reconcile_discovered_panes_into_runtime(
            &mut self.runtime,
            &mut self.buddies.controller,
            &mut self.pending_remote_sessions,
            &mut self.live_saved_session_slots,
            self.user_reordered_sessions,
            self.user_switched_session,
            &mut self.pruned_remote_hosts,
            &mut self.saved_remote_roster_hosts,
            &mut self.dismissed_remote_panes,
            &mut self.unadopted_remote_panes,
            &mut self.startup_fallback_shell_pending,
            &mut self.next_session_label_number,
        );
        for (session_id, custom_id) in restored_custom_buddies {
            if let Some(character) = self.resolve_custom_or_pack_character(&custom_id) {
                self.buddies
                    .controller
                    .set_custom_character_override(session_id, character);
            }
        }

        if adopted_linked_ticket {
            self.sync_tickets_to_controller();
        }
        if adopted_any || pruned_any || spawned_fallback_shell {
            outcome.chrome_dirty = true;
            self.persist_sessions_now();
        }
        if self.runtime.controller().active_session_id() != active_before {
            outcome.active_terminal_dirty = true;
        }

        match self.runtime.pump_events_detailed_at(now_ms) {
            Ok(pumped) => {
                outcome.active_terminal_dirty |= pumped.active_terminal_dirty;
                outcome.chrome_dirty |= pumped.chrome_dirty;
                outcome.background_output |= pumped.background_output;
            }
            Err(err) => {
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
        }

        match first_error {
            Some(err) => Err(err),
            None => Ok(outcome),
        }
    }

    /// Returns live remote `tmux` panes that were left unattached so the Session Tracker can list and attach them on demand.
    pub fn unadopted_remote_panes(&self) -> &[DiscoveredRemotePane] {
        &self.unadopted_remote_panes
    }

    /// Attaches an unadopted live remote `tmux` pane by `(host_id, pane_id)`, clearing any dismissed entry and persisting state.
    pub fn attach_unadopted_remote_pane(
        &mut self,
        host_id: &HostId,
        pane_id: &str,
        cx: &mut Context<Self>,
    ) -> Result<SessionId, CoreError> {
        let session_id = attach_unadopted_remote_pane_in_runtime(
            &mut self.runtime,
            &mut self.unadopted_remote_panes,
            &mut self.dismissed_remote_panes,
            host_id,
            pane_id,
        )?;
        if host_id != self.runtime.local_host_id() {
            self.saved_remote_roster_hosts.insert(host_id.clone());
        }
        self.startup_fallback_shell_pending = false;
        self.user_switched_session = true;
        bump_next_session_label_number(
            &mut self.next_session_label_number,
            self.runtime.controller().sessions().len(),
        );
        if let Err(err) = self.runtime.focus_session(session_id) {
            eprintln!("owo-mux failed to focus reattached remote session {session_id}: {err}");
        }
        self.dismiss_transient_overlays();
        self.last_terminal_pointer_position = None;
        self.last_error = None;
        self.last_toasted_error = None;
        if let Some(active_id) = self.runtime.controller().active_session_id()
            && self.toasts.dismiss_for_session(active_id)
        {
            self.reschedule_deadline_timer(cx);
        }
        self.snapshot_dirty = true;
        self.scroll_pixel_remainder = 0.0;
        self.persist_sessions_now();
        self.sync_active_session_repo(cx);
        self.sync_tickets_to_controller();
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();
        Ok(session_id)
    }

    /// Flushes all pending persistence writes synchronously during `on_app_quit` and marks shutdown persistence complete.
    pub(crate) fn persist_sessions_on_quit(&mut self) {
        if self.persisted_on_shutdown {
            self.persistence_worker.flush_and_join();
            if let Some(bridge) = self.terminal_bridge.as_mut() {
                bridge.shutdown_and_join();
            }
            return;
        }
        self.persist_sessions_now();
        self.persistence_worker.flush_and_join();
        self.persisted_on_shutdown = true;
        if let Some(bridge) = self.terminal_bridge.as_mut() {
            bridge.shutdown_and_join();
        }
    }

    /// Serializes and enqueues the current open Sessions (plus still-unadopted remote metadata) to `sessions.json` on the coalescing E-core writer.
    fn persist_sessions_now(&mut self) {
        self.last_sessions_cwd_hash = compute_sessions_cwd_hash(self.runtime.controller());
        self.sessions_cwd_dirty_since_ms = None;
        let Some(path) = self.sessions_state_path.as_deref() else {
            return;
        };
        let backend = self.runtime.session_backend();
        let state = capture_persisted_sessions_preserving_order(
            self.runtime.controller(),
            &self.buddies.controller,
            &self.pending_remote_sessions,
            &self.live_saved_session_slots,
            |session_id| backend.session_tmux_pane_id(session_id),
        )
        .with_sidebar_mode(self.sidebar_mode)
        .with_dismissed_remote_panes(self.dismissed_remote_panes.clone());
        let payload = serialize_sessions_state(&state);
        self.persistence_worker.enqueue(path.to_path_buf(), payload);
    }

    /// Serializes and enqueues the closed-session history list to `session-history.json` on the coalescing E-core writer.
    fn persist_session_history_now(&self) {
        if !self.session_history_persist_enabled {
            return;
        }
        let Some(path) = self.session_history_path.as_deref() else {
            return;
        };
        let payload = serialize_session_history(&self.session_history);
        self.persistence_worker.enqueue(path.to_path_buf(), payload);
    }

    /// Records a newly closed Session into `session_history`, enqueues `session-history.json` on the coalescing E-core writer,
    /// and refreshes any open Session Tracker modal so external closes stay live.
    fn record_closed_session_history(&mut self, entry: SessionHistoryEntry) {
        self.session_history.record(entry);
        self.persist_session_history_now();
        self.refresh_open_session_tracker();
    }

    /// Marks persisted session state dirty when any live Session's working directory or title changes.
    fn check_sessions_cwd_dirty(&mut self, now_ms: u64) {
        let next_hash = compute_sessions_cwd_hash(self.runtime.controller());
        if next_hash != self.last_sessions_cwd_hash {
            self.last_sessions_cwd_hash = next_hash;
            if self.sessions_cwd_dirty_since_ms.is_none() {
                self.sessions_cwd_dirty_since_ms = Some(now_ms);
            }
        }
    }

    /// Flushes debounced working-directory and title changes to `sessions.json` once `SESSIONS_CWD_SAVE_DEBOUNCE_MS` has elapsed.
    fn flush_debounced_sessions_if_due(&mut self, now_ms: u64) {
        if let Some(dirty_since) = self.sessions_cwd_dirty_since_ms
            && now_ms >= dirty_since
            && now_ms - dirty_since >= SESSIONS_CWD_SAVE_DEBOUNCE_MS
        {
            self.persist_sessions_now();
        }
    }

    /// Returns monotonic milliseconds elapsed since shell creation, saturating at `u64::MAX`.
    fn elapsed_ms(&self) -> u64 {
        // Clamp monotonic uptime to u64::MAX (~584 million years) so elapsed timestamps never fail.
        u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Explicitly detaches all local and remote `tmux -C` clients cleanly before app exit so sessions survive restarts.
    pub(crate) fn shutdown_sessions(&mut self) {
        self.runtime
            .session_backend_mut()
            .shutdown_all_tmux_clients();
    }

    /// Explicitly stops the `0o600` control socket listener and unlinks `control.sock` before app exit.
    pub(crate) fn shutdown_control_socket(&mut self) {
        self.control_rx = None;
        self._control_listener = None;
    }

    /// Explicitly releases the macOS Keep Alive IOKit assertion and unregisters power/display notifications before app exit (`RULE-025`).
    pub(crate) fn shutdown_keep_alive(&mut self) {
        self.power_env_observer = None;
        self.power_probe_fallback_next_ms = None;
        self.power_probe_requeue = false;
        if let Err(err) = self.keep_alive.disable() {
            eprintln!("owo-mux failed to release Keep Alive assertion on quit: {err}");
        }
    }

    /// Invalidates in-flight remote Artifact pulls and immediately deletes the `0o700` temp cache on disk before exit.
    ///
    /// Calls `RemoteArtifactCache::cleanup` explicitly so `[NSApp terminate:]` cannot leak any
    /// retained `fetch-*` directories even when detached background tasks still hold `Arc` clones.
    pub(crate) fn cleanup_remote_artifact_cache(&mut self) {
        self.dismiss_artifact_hover_preview_internal();
        self.remote_artifact_fetch.invalidate();
        self.cached_remote_artifacts.clear();
        if let Some(cache) = self.remote_artifact_cache.take() {
            cache.cleanup();
        }
    }

    /// Verifies that the main OwO Mux GPUI window is still open before mutating state (`PROG-064`).
    fn ensure_window_activatable(&self, cx: &Context<Self>) -> Result<(), ControlError> {
        if !cx.windows().contains(&self.window_handle) {
            return Err(ControlError::ExecutionFailed(
                "failed to activate OwO Mux window: window not found".into(),
            ));
        }
        Ok(())
    }

    /// Raises OwO Mux to the macOS foreground, makes the window key, and focuses the active terminal pane.
    ///
    /// Defers `cx.activate(true)` (`[NSApp activateIgnoringOtherApps:YES]`) onto the next foreground
    /// turn after `window_handle.update` returns so synchronous AppKit `windowDidBecomeKey:` callbacks
    /// never re-enter GPUI while `AppCell` is mutably borrowed by the event loop.
    fn activate_foreground_window(&mut self, cx: &mut Context<Self>) -> Result<(), ControlError> {
        self.ensure_window_activatable(cx)?;
        let focus_handle = self.focus_handle.clone();
        self.window_handle
            .update(cx, |_root, window, _cx| {
                focus_handle.focus(window);
                window.activate_window();
                window.refresh();
            })
            .map_err(|err| {
                ControlError::ExecutionFailed(format!("failed to activate OwO Mux window: {err}"))
            })?;
        cx.spawn(async move |_this, cx| {
            let _ = cx.update(|cx| cx.activate(true));
        })
        .detach();
        Ok(())
    }

    /// Resets Panel visibility to `LayoutPreset::Default`, expands the Left Sidebar, restores the default right-drawer width,
    /// invalidates the docked Artifact `WKWebView` host, persists `sessions.json`, and clears transient overlays and `last_error` (`RULE-027`).
    fn apply_reset_layout(&mut self, cx: &mut Context<Self>) -> Result<JsonValue, ControlError> {
        let layout = apply_default_layout_reset(&mut self.runtime, &mut self.sidebar_mode)?;
        self.right_drawer_resize.reset_all();
        self.artifact_panel.invalidate_bounds();
        self.sync_right_drawer_side_effects(cx);
        self.dismiss_transient_overlays();
        self.persist_sessions_now();
        self.reschedule_deadline_timer(cx);
        self.last_error = None;
        Ok(layout)
    }

    /// Restores the default Panel visibility layout, Expanded Sidebar mode, and right-drawer width (`Cmd+Shift+0`).
    pub(crate) fn reset_panel_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = self.apply_reset_layout(cx) {
            self.last_error = Some(err.to_string());
        } else {
            self.focus_handle.focus(window);
        }
        cx.notify();
    }

    /// GPUI action handler routing `ResetLayout` (`Cmd+Shift+0`) to `reset_panel_layout`, ignored while a modal overlay owns keyboard focus.
    fn handle_reset_layout(
        &mut self,
        _: &ResetLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_open_modal_overlay() {
            return;
        }
        self.reset_panel_layout(window, cx);
    }

    /// Drains pending `control.sock` commands on the GPUI thread, skipping any whose caller already timed out.
    /// Returns `true` if any command mutated UI state requiring a repaint.
    fn drain_control_commands(&mut self, cx: &mut Context<Self>) -> bool {
        let mut pending = Vec::new();
        if let Some(rx) = &self.control_rx {
            while let Ok(request) = rx.try_recv() {
                pending.push(request);
            }
        }
        let mut ui_changed = false;
        for request in pending {
            if self.control_rx.is_none() {
                break;
            }
            if request.timed_out.load(Ordering::SeqCst) {
                continue;
            }
            ui_changed |=
                self.execute_control_command(request.command, request.reply, request.timed_out, cx);
        }
        if ui_changed {
            self.reschedule_deadline_timer_if_sooner(cx);
        }
        ui_changed
    }

    /// Routes one validated `ControlCommand` to async (`dispatch_ticket`, `confirm_ticket_launcher`, `capture_screenshot`, `quit`) or synchronous handling.
    fn execute_control_command(
        &mut self,
        command: ControlCommand,
        reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
        timed_out: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) -> bool {
        match command {
            ControlCommand::DispatchTicket {
                ticket_id,
                host_id,
                agent,
            } => {
                self.execute_control_dispatch_ticket(
                    ticket_id, host_id, agent, reply, timed_out, cx,
                );
                false
            }
            ControlCommand::ConfirmTicketLauncher => {
                self.execute_control_confirm_launcher(reply, timed_out, cx)
            }
            ControlCommand::CaptureScreenshot {
                window,
                open,
                output,
            } => {
                self.execute_control_capture_screenshot(window, open, output, reply, timed_out, cx);
                false
            }
            ControlCommand::NavigateUi {
                target: UiNavigationTarget::Settings { open, tab },
            } => {
                if open {
                    if let Some(next_tab) = tab {
                        self.requested_settings_tab = Some(next_tab);
                    }
                } else {
                    self.requested_settings_tab = None;
                }
                let slot = Rc::clone(&self.settings_slot);
                let settings_window_id = Rc::clone(&self.settings_window_id);
                let action = if open { "open" } else { "close" };
                cx.spawn(async move |this, cx| {
                    if timed_out.load(Ordering::SeqCst) {
                        return;
                    }
                    let _ = cx.update(|cx| {
                        if let Some(cockpit) = this.upgrade() {
                            if open {
                                settings_window::SettingsWindow::open_for_tab(
                                    &cockpit,
                                    &slot,
                                    &settings_window_id,
                                    tab,
                                    cx,
                                );
                            } else {
                                settings_window::close_settings_window_if_open(
                                    &slot,
                                    &settings_window_id,
                                    cx,
                                );
                            }
                        }
                    });
                    let result = this
                        .update(cx, |shell, cx| {
                            cx.notify();
                            let ui = shell.ui_state_snapshot(cx);
                            let windows = shell.windows_state_snapshot(cx);
                            serialize_navigate_ui_payload("settings", action, &ui, &windows)
                        })
                        .map_err(|err| {
                            ControlError::ExecutionFailed(format!(
                                "failed to inspect cockpit after settings navigation: {err}"
                            ))
                        });
                    let _ = reply.send(result);
                })
                .detach();
                false
            }
            ControlCommand::Quit => {
                self.control_rx = None;
                self.persist_sessions_on_quit();
                let mut out = BTreeMap::new();
                out.insert("quitting".into(), JsonValue::Bool(true));
                let _ = reply.send(Ok(JsonValue::Object(out)));
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(CONTROL_QUIT_FLUSH_DELAY)
                        .await;
                    if let Err(err) = this.update(cx, |shell, _cx| {
                        shell.shutdown_sessions();
                        shell.shutdown_control_socket();
                        shell.shutdown_keep_alive();
                        shell.cleanup_remote_artifact_cache();
                    }) {
                        eprintln!("owo-mux control quit socket cleanup skipped: {err}");
                    }
                    if let Err(err) = cx.update(|cx| cx.quit()) {
                        eprintln!("owo-mux control quit dispatch failed: {err}");
                    }
                })
                .detach();
                false
            }
            other => {
                let (result, changed) = self.execute_sync_control_command(other, cx);
                let _ = reply.send(result);
                changed
            }
        }
    }

    /// Executes a synchronous `ControlCommand` against `CockpitShell`, returning `(json_result, ui_changed)`.
    fn execute_sync_control_command(
        &mut self,
        command: ControlCommand,
        cx: &mut Context<Self>,
    ) -> (Result<JsonValue, ControlError>, bool) {
        match command {
            ControlCommand::GetState => {
                let controller = self.runtime.controller();
                let host_statuses = self.build_host_connection_statuses();
                let configured_tmux_hosts =
                    self.runtime.session_backend().configured_tmux_host_ids();
                let tmux_hosts_synced =
                    are_all_tmux_hosts_synced(&configured_tmux_hosts, &self.pruned_remote_hosts);
                let keep_alive_summary = self
                    .keep_alive
                    .summary(controller.hosts(), controller.sessions());
                let artifact = self.build_artifact_state_snapshot();
                let tickets = self.build_tickets_state_snapshot();
                let settings = self.settings_state_snapshot();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                let snapshot = CockpitStateSnapshot {
                    controller,
                    buddies: &self.buddies.controller,
                    now_ms: self.elapsed_ms(),
                    host_statuses: &host_statuses,
                    tmux_hosts_synced,
                    theme_preset: self.theme_preset,
                    theme_colors: self.theme_colors,
                    settings: &settings,
                    ui: &ui,
                    windows: &windows,
                    wasm_panels: &self.registered_wasm_panels,
                    active_wasm_panel_id: self.active_wasm_panel_id.as_deref(),
                    keep_alive_summary: &keep_alive_summary,
                    keep_alive_popover_open: false,
                    keep_alive_error: self.keep_alive_error.as_deref(),
                    artifact: &artifact,
                    tickets: &tickets,
                    last_error: self.last_error.as_deref(),
                };
                (Ok(serialize_cockpit_state(&snapshot)), false)
            }
            ControlCommand::GetSettings => (
                Ok(serialize_settings_state_payload(
                    &self.settings_state_snapshot(),
                )),
                false,
            ),
            ControlCommand::UpdateSettings {
                theme_preset,
                custom_palette_id,
                attention_color,
                icon_pack,
                custom_buddy_id,
                apply_to_all,
                show_inline_buddies,
                default_sidebar_mode,
                terminal_font_size_px,
                ambient_visible,
                ambient_preset,
                custom_ambient_id,
                dangerously_skip_permissions,
                confirm_close_session,
                keep_alive_enabled,
                notifications,
                status_bar,
                terminal,
                reset_terminal_defaults,
            } => {
                if let Some(ref custom_id) = custom_palette_id
                    && self.assets.palette(custom_id).is_none()
                {
                    return (
                        Err(ControlError::InvalidParams {
                            tool: "update_settings".into(),
                            message: format!(
                                "unknown theme preset `{custom_id}` (expected owo-brass, midnight, nord, gruvbox, catppuccin, tokyo_night, monochrome_dark, slate-light, monochrome_light, or a saved custom palette id)"
                            ),
                        }),
                        false,
                    );
                }
                if let Some(ref custom_id) = custom_ambient_id
                    && self.assets.ambient(custom_id).is_none()
                {
                    return (
                        Err(ControlError::InvalidParams {
                            tool: "update_settings".into(),
                            message: format!(
                                "unknown ambient preset `{custom_id}` (expected aurora_drift, liquid_plasma, breathing_moire, lava_flow, aquarium, space, assembly_line, or a saved custom ambient id)"
                            ),
                        }),
                        false,
                    );
                }
                let resolved_custom_buddy = match custom_buddy_id {
                    Some(Some(ref buddy_id)) => {
                        let Some(character) = self.resolve_custom_or_pack_character(buddy_id)
                        else {
                            return (
                                Err(ControlError::Asset(owo_mux_core::AssetError::NotFound {
                                    category: owo_mux_core::AssetCategory::Buddy,
                                    id: buddy_id.clone(),
                                })),
                                false,
                            );
                        };
                        Some(Some(character))
                    }
                    Some(None) => Some(None),
                    None => None,
                };
                if let Some(enabled) = keep_alive_enabled
                    && let Err(err) = self.set_keep_alive_enabled(enabled, cx)
                {
                    return (Err(ControlError::Core(err)), false);
                }
                if let Some(visible) = ambient_visible
                    && let Err(err) = self.set_ambient_visible(visible, cx)
                {
                    return (Err(ControlError::Core(err)), false);
                }
                if let Some(custom_id) = custom_palette_id {
                    if let Some(next_attention) = attention_color {
                        self.app_settings.attention_color = next_attention.to_option();
                        self.persist_settings_now();
                    }
                    self.set_custom_palette(&custom_id, cx);
                } else if theme_preset.is_some() || attention_color.is_some() {
                    let _ = self.apply_theme_update(
                        theme_preset,
                        attention_color.map(AttentionColorUpdate::to_option),
                        None,
                        cx,
                    );
                }
                if let Some(maybe_character) = resolved_custom_buddy {
                    if apply_to_all {
                        self.buddies.controller.clear_all_sprite_overrides();
                    }
                    self.buddies
                        .controller
                        .set_active_custom_buddy(maybe_character);
                    self.persist_asset_selections_now();
                    self.persist_sessions_now();
                    self.reschedule_deadline_timer_if_sooner(cx);
                } else if apply_to_all {
                    let target_pack =
                        icon_pack.unwrap_or_else(|| self.buddies.controller.active_pack());
                    self.apply_icon_pack_to_all(target_pack, cx);
                } else if let Some(pack) = icon_pack {
                    self.set_active_icon_pack(pack, cx);
                }
                if let Some(visible) = show_inline_buddies {
                    self.set_show_inline_buddies(visible, cx);
                }
                if let Some(mode) = default_sidebar_mode {
                    self.set_default_sidebar_mode(mode, cx);
                }
                if reset_terminal_defaults {
                    self.reset_terminal_settings(cx);
                }
                if !terminal.is_empty() {
                    let mut effective_terminal = *terminal;
                    if effective_terminal.font_size_px.is_none()
                        && let Some(font_px) = terminal_font_size_px
                    {
                        effective_terminal.font_size_px = Some(font_px);
                    }
                    if let Err(err) = self.apply_terminal_settings_update(effective_terminal, cx) {
                        return (Err(ControlError::ExecutionFailed(err)), false);
                    }
                } else if let Some(font_px) = terminal_font_size_px {
                    self.set_terminal_font_size_px(font_px, None, cx);
                }
                if let Some(custom_id) = custom_ambient_id {
                    self.set_custom_ambient(&custom_id, cx);
                } else if let Some(preset) = ambient_preset {
                    self.set_ambient_preset(preset, cx);
                }
                if let Some(enabled) = dangerously_skip_permissions {
                    self.set_dangerously_skip_permissions(enabled, cx);
                }
                if let Some(enabled) = confirm_close_session {
                    self.set_confirm_close_session(enabled, cx);
                }
                if !notifications.is_empty() {
                    self.apply_notification_settings_update(notifications, cx);
                }
                if !status_bar.is_empty() {
                    self.apply_status_bar_settings_update(status_bar, cx);
                }
                cx.notify();
                (
                    Ok(serialize_settings_state_payload(
                        &self.settings_state_snapshot(),
                    )),
                    true,
                )
            }
            ControlCommand::ListTerminalThemes => (
                Ok(serialize_terminal_themes_payload(
                    self.app_settings.terminal.ansi_palette_preset,
                )),
                false,
            ),
            ControlCommand::ImportGhosttyConfig {
                path,
                content,
                dry_run,
            } => {
                let (source, update, report) =
                    match resolve_and_parse_ghostty_import(path.as_deref(), content.as_deref()) {
                        Ok(parsed) => parsed,
                        Err(err) => return (Err(err), false),
                    };
                if dry_run {
                    let mut preview = self.settings_state_snapshot();
                    preview.terminal.apply_update(&update);
                    preview.terminal = preview.terminal.sanitized();
                    preview.terminal_font_size_px = preview.terminal.font_size_px;
                    return (
                        Ok(serialize_ghostty_import_payload(
                            false, &source, &report, &preview,
                        )),
                        false,
                    );
                }
                if let Err(err) = self.apply_terminal_settings_update(update, cx) {
                    return (Err(ControlError::ExecutionFailed(err)), false);
                }
                (
                    Ok(serialize_ghostty_import_payload(
                        true,
                        &source,
                        &report,
                        &self.settings_state_snapshot(),
                    )),
                    true,
                )
            }
            ControlCommand::SendToast {
                kind,
                title,
                body,
                session_id,
                action,
                action_label,
            } => {
                if let Some(sid) = session_id
                    && self.runtime.controller().session(sid).is_none()
                {
                    return (
                        Err(ControlError::ExecutionFailed(format!(
                            "session {sid} does not exist"
                        ))),
                        false,
                    );
                }
                let mut request = ToastRequest::new(kind, title);
                if let Some(body_text) = body {
                    request = request.with_body(body_text);
                }
                if let Some(sid) = session_id {
                    request = request.with_session_id(sid);
                }
                if let Some(act) = action {
                    request = request.with_action(act.into_button(action_label.as_deref()));
                }
                let outcome = self.push_toast(request, cx);
                let created = outcome.toast_id.and_then(|id| self.toasts.get(id));
                let payload =
                    serialize_send_toast_payload(outcome, created, self.toasts.toasts().len());
                (Ok(payload), outcome.shown)
            }
            ControlCommand::DismissToasts { toast_id } => {
                let dismissed = match toast_id {
                    Some(id) => usize::from(self.toasts.dismiss(id)),
                    None => self.toasts.dismiss_all(),
                };
                if dismissed > 0 {
                    self.reschedule_deadline_timer(cx);
                    cx.notify();
                }
                (
                    Ok(serialize_dismiss_toasts_payload(
                        dismissed,
                        self.toasts.toasts().len(),
                    )),
                    dismissed > 0,
                )
            }
            ControlCommand::NavigateUi { target } => self.execute_sync_navigate_ui(target, cx),
            ControlCommand::CaptureScreenshot { .. } => (
                Err(ControlError::ExecutionFailed(
                    "capture_screenshot must run on the async control dispatcher".into(),
                )),
                false,
            ),
            ControlCommand::ListPanels => (
                Ok(serialize_panels_payload(
                    self.runtime.controller().panels(),
                    &self.registered_wasm_panels,
                    self.active_wasm_panel_id.as_deref(),
                )),
                false,
            ),
            ControlCommand::TogglePanel { slot } => {
                if slot == PanelSlot::Transcripts && !self.effective_speak_transcripts_enabled() {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "OwO Speak Dictation tab is unavailable (install OwO Speak or set speak_tab_mode = always)".into(),
                        )),
                        false,
                    );
                }
                match self.runtime.toggle_panel(slot) {
                    Ok(visible) => {
                        self.sync_right_drawer_side_effects(cx);
                        if slot == PanelSlot::Transcripts && visible {
                            self.refresh_speak_transcripts_inner(false, false, cx);
                            self.reschedule_deadline_timer_if_sooner(cx);
                        }
                        self.last_error = None;
                        let mut out = BTreeMap::new();
                        out.insert("slot".into(), JsonValue::String(slot.as_str().into()));
                        out.insert("visible".into(), JsonValue::Bool(visible));
                        out.insert(
                            "layout".into(),
                            serialize_layout_payload(self.runtime.controller()),
                        );
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::ResetLayout => match self.apply_reset_layout(cx) {
                Ok(layout) => (Ok(layout), true),
                Err(err) => (Err(err), false),
            },
            ControlCommand::CloseArtifact => {
                let had_active_artifact = self.artifact_panel.active_artifact().is_some();
                let ui_changed = had_active_artifact
                    || self.artifact_panel.error_message().is_some()
                    || self.remote_artifact_fetch.in_flight_label().is_some()
                    || self.active_wasm_panel_id.is_some();
                self.artifact_panel.close();
                self.remote_artifact_fetch.invalidate();
                self.sync_artifact_hot_reload_task(cx);
                self.active_wasm_panel_id = None;
                let mut out = BTreeMap::new();
                out.insert("closed".into(), JsonValue::Bool(true));
                out.insert(
                    "had_active_artifact".into(),
                    JsonValue::Bool(had_active_artifact),
                );
                (Ok(JsonValue::Object(out)), ui_changed)
            }
            ControlCommand::OpenArtifact { target, title } => {
                let resolved = match ArtifactResolver::resolve_user_input(&target) {
                    Ok(resolved) => resolved,
                    Err(err) => return (Err(ControlError::Artifact(err)), false),
                };
                let kind = resolved.kind();
                let display_title = title.clone().unwrap_or_else(|| resolved.display_label());
                // Open Artifact BEFORE flipping panel visibility so failures leave layout unchanged (`PROG-064`).
                self.remote_artifact_fetch.invalidate();
                if let Err(err) = self.artifact_panel.open_artifact(resolved) {
                    self.artifact_panel.set_error(err.to_string());
                    return (Err(ControlError::Core(err)), true);
                }
                self.sync_artifact_hot_reload_task(cx);
                self.artifact_panel.set_custom_title(title);
                if let Err(err) = self.runtime.set_panel_visible(PanelSlot::Artifact, true) {
                    return (Err(ControlError::Core(err)), true);
                }
                self.sync_right_drawer_side_effects(cx);
                self.active_wasm_panel_id = None;
                let mut out = BTreeMap::new();
                out.insert("opened".into(), JsonValue::Bool(true));
                out.insert(
                    "kind".into(),
                    JsonValue::String(artifact_kind_wire_name(kind).into()),
                );
                out.insert("target".into(), JsonValue::String(target));
                out.insert("title".into(), JsonValue::String(display_title));
                out.insert(
                    "url".into(),
                    match self.artifact_panel.active_url() {
                        Some(url) => JsonValue::String(url.to_string()),
                        None => JsonValue::Null,
                    },
                );
                out.insert(
                    "revision".into(),
                    match self.artifact_panel.revision() {
                        Some(rev) => JsonValue::Integer(i64::try_from(rev).unwrap_or(i64::MAX)),
                        None => JsonValue::Null,
                    },
                );
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::RegisterWasmPanel {
                id,
                path,
                title,
                open,
            } => {
                let resolved = match ArtifactResolver::resolve_target(
                    &ArtifactTarget::WasmModuleDirectory(path.clone()),
                ) {
                    Ok(resolved) => resolved,
                    Err(err) => return (Err(ControlError::Artifact(err)), false),
                };
                let kind = resolved.kind();
                let display_title = title.unwrap_or_else(|| id.clone());
                if open {
                    self.remote_artifact_fetch.invalidate();
                    if let Err(err) = self.artifact_panel.open_artifact(resolved) {
                        self.artifact_panel.set_error(err.to_string());
                        return (Err(ControlError::Core(err)), true);
                    }
                    self.sync_artifact_hot_reload_task(cx);
                    self.artifact_panel
                        .set_custom_title(Some(display_title.clone()));
                    if let Err(err) = self.runtime.set_panel_visible(PanelSlot::Artifact, true) {
                        return (Err(ControlError::Core(err)), true);
                    }
                    self.sync_right_drawer_side_effects(cx);
                    self.active_wasm_panel_id = Some(id.clone());
                }
                self.registered_wasm_panels.insert(
                    id.clone(),
                    RegisteredWasmPanel {
                        id: id.clone(),
                        title: display_title.clone(),
                        path: path.clone(),
                    },
                );
                let mut out = BTreeMap::new();
                out.insert("id".into(), JsonValue::String(id));
                out.insert("title".into(), JsonValue::String(display_title));
                out.insert("path".into(), JsonValue::String(path));
                out.insert(
                    "kind".into(),
                    JsonValue::String(artifact_kind_wire_name(kind).into()),
                );
                out.insert("opened".into(), JsonValue::Bool(open));
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::ReloadPanel { panel_id } => {
                let target_id = panel_id.unwrap_or_else(|| "artifact".into());
                if target_id == "tickets" {
                    self.refresh_tickets(cx);
                    let mut out = BTreeMap::new();
                    out.insert("reloaded".into(), JsonValue::Bool(true));
                    out.insert("panel_id".into(), JsonValue::String(target_id));
                    return (Ok(JsonValue::Object(out)), true);
                }
                if let Some(registered) = self.registered_wasm_panels.get(&target_id).cloned() {
                    let re_resolved = match ArtifactResolver::resolve_target(
                        &ArtifactTarget::WasmModuleDirectory(registered.path.clone()),
                    ) {
                        Ok(resolved) => resolved,
                        Err(err) => return (Err(ControlError::Artifact(err)), false),
                    };
                    self.remote_artifact_fetch.invalidate();
                    if let Err(err) = self.artifact_panel.open_artifact(re_resolved) {
                        self.artifact_panel.set_error(err.to_string());
                        return (Err(ControlError::Core(err)), true);
                    }
                    self.sync_artifact_hot_reload_task(cx);
                    self.artifact_panel.set_custom_title(Some(registered.title));
                    if let Err(err) = self.runtime.set_panel_visible(PanelSlot::Artifact, true) {
                        return (Err(ControlError::Core(err)), true);
                    }
                    self.sync_right_drawer_side_effects(cx);
                    self.active_wasm_panel_id = Some(target_id.clone());
                } else if target_id == "artifact" {
                    if let Err(err) = self.artifact_panel.reload() {
                        self.artifact_panel.set_error(err.to_string());
                        return (Err(ControlError::Core(err)), true);
                    }
                } else {
                    return (
                        Err(ControlError::ExecutionFailed(format!(
                            "unknown panel id `{target_id}`"
                        ))),
                        false,
                    );
                }
                let mut out = BTreeMap::new();
                out.insert("reloaded".into(), JsonValue::Bool(true));
                out.insert("panel_id".into(), JsonValue::String(target_id));
                out.insert(
                    "revision".into(),
                    match self.artifact_panel.revision() {
                        Some(rev) => JsonValue::Integer(i64::try_from(rev).unwrap_or(i64::MAX)),
                        None => JsonValue::Null,
                    },
                );
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::SetLayout {
                preset,
                sidebar,
                buddies_sliver,
                tickets,
                artifact,
            } => {
                let result = apply_layout_to_runtime(
                    &mut self.runtime,
                    preset,
                    sidebar,
                    buddies_sliver,
                    tickets,
                    artifact,
                );
                if result.is_ok() {
                    self.sync_right_drawer_side_effects(cx);
                    if let Some(layout_preset) = preset {
                        let target_mode = sidebar_mode_for_layout_preset(layout_preset);
                        self.set_sidebar_mode(target_mode, cx);
                    }
                }
                let changed = result.is_ok();
                (result, changed)
            }
            ControlCommand::SetTheme {
                preset,
                custom_palette_id,
                overrides,
            } => {
                if let Some(custom_id) = custom_palette_id {
                    let Some(palette) = self.assets.palette(&custom_id).cloned() else {
                        return (
                            Err(ControlError::InvalidParams {
                                tool: "set_theme".into(),
                                message: format!(
                                    "unknown theme preset `{custom_id}` (expected owo-brass, midnight, nord, gruvbox, catppuccin, tokyo_night, monochrome_dark, slate-light, monochrome_light, or a saved custom palette id)"
                                ),
                            }),
                            false,
                        );
                    };
                    self.custom_palette_id = Some(custom_id.clone());
                    self.theme_colors = palette
                        .colors
                        .with_attention_color(self.app_settings.attention_color)
                        .with_overrides(&overrides);
                    *self.shaped_row_cache.borrow_mut() = ShapedRowCache::new();
                    self.persist_asset_selections_now();
                    cx.notify();
                    let mut out = BTreeMap::new();
                    out.insert("preset".into(), JsonValue::String(custom_id));
                    out.insert("is_custom".into(), JsonValue::Bool(true));
                    out.insert("colors".into(), self.theme_colors.to_json());
                    (Ok(JsonValue::Object(out)), true)
                } else {
                    let changed = self.apply_theme_update(preset, None, Some(&overrides), cx);
                    let mut out = BTreeMap::new();
                    out.insert(
                        "preset".into(),
                        JsonValue::String(
                            self.custom_palette_id
                                .clone()
                                .unwrap_or_else(|| self.theme_preset.as_str().into()),
                        ),
                    );
                    out.insert(
                        "is_custom".into(),
                        JsonValue::Bool(self.custom_palette_id.is_some()),
                    );
                    out.insert("colors".into(), self.theme_colors.to_json());
                    (Ok(JsonValue::Object(out)), changed)
                }
            }
            ControlCommand::CreatePalette { palette, activate } => {
                match self.assets.save_palette(palette) {
                    Ok(saved) => {
                        if activate || self.custom_palette_id.as_deref() == Some(saved.id.as_str())
                        {
                            self.set_custom_palette(&saved.id, cx);
                        } else {
                            cx.notify();
                        }
                        let mut out = BTreeMap::new();
                        out.insert("palette".into(), saved.to_json());
                        out.insert("activated".into(), JsonValue::Bool(activate));
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Asset(err)), false),
                }
            }
            ControlCommand::ListPalettes => (
                Ok(serialize_palettes_list_payload(
                    &self.assets,
                    self.theme_preset,
                    self.custom_palette_id.as_deref(),
                )),
                false,
            ),
            ControlCommand::DeletePalette { id } => match self.assets.delete_palette(&id) {
                Ok(removed) => {
                    let mut reset_to_builtin = false;
                    if self.custom_palette_id.as_deref() == Some(id.as_str()) {
                        self.custom_palette_id = None;
                        self.theme_colors = ThemeColors::resolve(
                            self.theme_preset,
                            self.app_settings.attention_color,
                        );
                        *self.shaped_row_cache.borrow_mut() = ShapedRowCache::new();
                        self.persist_asset_selections_now();
                        reset_to_builtin = true;
                    }
                    cx.notify();
                    let mut out = BTreeMap::new();
                    out.insert("deleted".into(), JsonValue::String(removed.id));
                    out.insert("reset_to_builtin".into(), JsonValue::Bool(reset_to_builtin));
                    (Ok(JsonValue::Object(out)), true)
                }
                Err(err) => (Err(ControlError::Asset(err)), false),
            },
            ControlCommand::CreateAmbient { spec, activate } => {
                match self.assets.save_ambient(spec) {
                    Ok(saved) => {
                        if activate {
                            let _ = self.set_ambient_visible(true, cx);
                            self.set_custom_ambient(&saved.id, cx);
                        } else if self.ambient_sliver.custom_ambient_id() == Some(saved.id.as_str())
                        {
                            self.ambient_sliver
                                .set_custom_ambient(Arc::new(saved.clone()));
                            cx.notify();
                        } else {
                            cx.notify();
                        }
                        let mut out = BTreeMap::new();
                        out.insert("ambient".into(), saved.to_json());
                        out.insert("activated".into(), JsonValue::Bool(activate));
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Asset(err)), false),
                }
            }
            ControlCommand::ListAmbients => (
                Ok(serialize_ambients_list_payload(
                    &self.assets,
                    self.ambient_sliver.preset(),
                    self.ambient_sliver.custom_ambient_id(),
                )),
                false,
            ),
            ControlCommand::DeleteAmbient { id } => match self.assets.delete_ambient(&id) {
                Ok(removed) => {
                    let mut reset_to_builtin = false;
                    let _ = self.ambient_sliver.clear_preview_if_custom(&id);
                    if self.ambient_sliver.custom_ambient_id() == Some(id.as_str()) {
                        self.ambient_sliver.clear_custom_ambient();
                        self.persist_ambient_state_now();
                        reset_to_builtin = true;
                    }
                    cx.notify();
                    let mut out = BTreeMap::new();
                    out.insert("deleted".into(), JsonValue::String(removed.id));
                    out.insert("reset_to_builtin".into(), JsonValue::Bool(reset_to_builtin));
                    (Ok(JsonValue::Object(out)), true)
                }
                Err(err) => (Err(ControlError::Asset(err)), false),
            },
            ControlCommand::CreateBuddySprite {
                id,
                label,
                description,
                states,
                session_id,
                apply_to_all,
            } => {
                if let Some(sid) = session_id
                    && self.runtime.controller().session(sid).is_none()
                {
                    return (
                        Err(ControlError::Core(CoreError::UnknownSession(sid))),
                        false,
                    );
                }
                for inputs in states.values() {
                    for input in inputs {
                        if let owo_mux_core::CustomBuddyFrameInput::Png { bytes } = input
                            && let Err(reason) = decode_custom_buddy_png(bytes)
                        {
                            return (
                                Err(ControlError::Asset(owo_mux_core::AssetError::Validation {
                                    category: owo_mux_core::AssetCategory::Buddy,
                                    message: format!("invalid PNG frame: {reason}"),
                                })),
                                false,
                            );
                        }
                    }
                }
                match self
                    .assets
                    .create_buddy_sprite(&id, label, description, states)
                {
                    Ok(saved) => match saved.to_character(decode_custom_buddy_png) {
                        Ok(character) => {
                            self.custom_buddy_characters
                                .insert(saved.id.clone(), Arc::clone(&character));
                            self.buddies
                                .controller
                                .refresh_custom_buddy(Arc::clone(&character));
                            if apply_to_all {
                                self.buddies.controller.clear_all_sprite_overrides();
                                self.buddies
                                    .controller
                                    .set_active_custom_buddy(Some(Arc::clone(&character)));
                                self.persist_asset_selections_now();
                                self.persist_sessions_now();
                            } else if let Some(sid) = session_id {
                                self.buddies
                                    .controller
                                    .set_custom_character_override(sid, character);
                                self.persist_sessions_now();
                            }
                            self.reschedule_deadline_timer_if_sooner(cx);
                            cx.notify();
                            let mut out = BTreeMap::new();
                            out.insert("buddy".into(), saved.summary_to_json());
                            out.insert("applied_to_all".into(), JsonValue::Bool(apply_to_all));
                            if let Some(sid) = session_id {
                                out.insert("session_id".into(), session_id_to_json(sid));
                            }
                            (Ok(JsonValue::Object(out)), true)
                        }
                        Err(err) => (Err(ControlError::Asset(err)), false),
                    },
                    Err(err) => (Err(ControlError::Asset(err)), false),
                }
            }
            ControlCommand::ListBuddySprites => (
                Ok(serialize_buddy_sprites_list_payload(
                    &self.assets,
                    self.buddies.controller.active_custom_buddy_id(),
                )),
                false,
            ),
            ControlCommand::DeleteBuddySprite { id } => {
                match self.assets.delete_buddy_sprite(&id) {
                    Ok(removed) => {
                        self.custom_buddy_characters.remove(&id);
                        let cleared = self.buddies.controller.clear_custom_buddy_by_id(&id);
                        if cleared {
                            self.persist_asset_selections_now();
                            self.persist_sessions_now();
                        }
                        self.reschedule_deadline_timer_if_sooner(cx);
                        cx.notify();
                        let mut out = BTreeMap::new();
                        out.insert("deleted".into(), JsonValue::String(removed.id));
                        out.insert("cleared_references".into(), JsonValue::Bool(cleared));
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Asset(err)), false),
                }
            }
            ControlCommand::GetKeepAliveStatus => {
                let controller = self.runtime.controller();
                let summary = self
                    .keep_alive
                    .summary(controller.hosts(), controller.sessions());
                (
                    Ok(serialize_keep_alive_payload(
                        &summary,
                        false,
                        self.keep_alive_error.as_deref(),
                    )),
                    false,
                )
            }
            ControlCommand::ToggleKeepAlive => (self.apply_keep_alive_toggle(cx), true),
            ControlCommand::SetKeepAlivePopover { action } => {
                let controller = self.runtime.controller();
                let summary = self
                    .keep_alive
                    .summary(controller.hosts(), controller.sessions());
                (
                    handle_removed_keep_alive_popover(
                        action,
                        &summary,
                        self.keep_alive_error.as_deref(),
                    ),
                    false,
                )
            }
            ControlCommand::SetBuddySprite { session_id, sprite } => match sprite {
                BuddySpriteCommand::CustomBuddy { id } => {
                    if self.runtime.controller().session(session_id).is_none() {
                        return (
                            Err(ControlError::Core(CoreError::UnknownSession(session_id))),
                            false,
                        );
                    }
                    let Some(character) = self.resolve_custom_or_pack_character(&id) else {
                        return (
                            Err(ControlError::Asset(owo_mux_core::AssetError::NotFound {
                                category: owo_mux_core::AssetCategory::Buddy,
                                id,
                            })),
                            false,
                        );
                    };
                    self.buddies
                        .controller
                        .set_custom_character_override(session_id, character);
                    self.persist_sessions_now();
                    self.reschedule_deadline_timer_if_sooner(cx);
                    let mut out = BTreeMap::new();
                    out.insert("session_id".into(), session_id_to_json(session_id));
                    out.insert("mode".into(), JsonValue::String("custom_buddy".into()));
                    out.insert("custom_buddy_id".into(), JsonValue::String(id));
                    (Ok(JsonValue::Object(out)), true)
                }
                other => {
                    let result = apply_buddy_sprite_command(
                        self.runtime.controller(),
                        &mut self.buddies.controller,
                        session_id,
                        other,
                    );
                    let changed = result.is_ok();
                    if changed {
                        self.persist_sessions_now();
                    }
                    (result, changed)
                }
            },
            ControlCommand::SetBuddyNote { session_id, note } => {
                let result = apply_buddy_note_command(
                    self.runtime.controller(),
                    &mut self.buddies.controller,
                    session_id,
                    note,
                );
                let changed = result.is_ok();
                if changed {
                    self.persist_sessions_now();
                }
                (result, changed)
            }
            ControlCommand::ListSessions { host_id, status } => {
                let mut payload = execute_list_sessions(
                    self.runtime.controller(),
                    &self.buddies.controller,
                    self.elapsed_ms(),
                    host_id.as_ref(),
                    status,
                );
                let backend = self.runtime.session_backend();
                attach_tmux_pane_ids_to_session_list(&mut payload, |session_id| {
                    backend.session_tmux_pane_id(session_id)
                });
                (Ok(payload), false)
            }
            ControlCommand::GetSessionStatus { session_id } => {
                let result = execute_get_session_status(
                    self.runtime.controller(),
                    &self.buddies.controller,
                    self.elapsed_ms(),
                    session_id,
                )
                .map(|mut payload| {
                    let pane_id = self
                        .runtime
                        .session_backend()
                        .session_tmux_pane_id(session_id);
                    attach_tmux_pane_id_to_session_object(&mut payload, pane_id);
                    payload
                });
                (result, false)
            }
            ControlCommand::FocusSession { target, activate } => {
                let resolved_id = match target {
                    FocusTarget::SessionId(session_id) => {
                        if self.runtime.controller().session(session_id).is_none() {
                            return (
                                Err(ControlError::Core(CoreError::UnknownSession(session_id))),
                                false,
                            );
                        }
                        session_id
                    }
                    FocusTarget::Index(one_based_index) => {
                        let sessions = self.runtime.controller().sessions();
                        let Some(session) = one_based_index
                            .checked_sub(1)
                            .and_then(|idx| sessions.get(idx))
                        else {
                            return (
                                Err(ControlError::Core(CoreError::SessionIndexOutOfRange {
                                    index: one_based_index,
                                    count: sessions.len(),
                                })),
                                false,
                            );
                        };
                        session.id
                    }
                };
                if activate && let Err(err) = self.ensure_window_activatable(cx) {
                    return (Err(err), false);
                }
                let previous_active = self.runtime.controller().active_session_id();
                self.runtime.set_timestamp_ms(self.elapsed_ms());
                if let Err(err) = self.runtime.focus_session(resolved_id) {
                    return (Err(ControlError::Core(err)), false);
                }
                self.finish_control_focus_transition(
                    previous_active != Some(resolved_id),
                    activate,
                    cx,
                )
                .map(|()| {
                    let mut out = BTreeMap::new();
                    out.insert("focused".into(), JsonValue::Bool(true));
                    out.insert("active_session_id".into(), session_id_to_json(resolved_id));
                    out.insert("activated".into(), JsonValue::Bool(activate));
                    JsonValue::Object(out)
                })
                .map_or_else(|err| (Err(err), true), |payload| (Ok(payload), true))
            }
            ControlCommand::CycleSession {
                direction,
                activate,
            } => {
                if self.runtime.controller().sessions().is_empty() {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "no sessions open to cycle".into(),
                        )),
                        false,
                    );
                }
                if activate && let Err(err) = self.ensure_window_activatable(cx) {
                    return (Err(err), false);
                }
                let previous_active = self.runtime.controller().active_session_id();
                self.runtime.set_timestamp_ms(self.elapsed_ms());
                let focused_id = match direction {
                    CycleDirection::Next => self.runtime.focus_next_session(),
                    CycleDirection::Prev => self.runtime.focus_previous_session(),
                };
                let Some(focused_id) = focused_id else {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "no sessions open to cycle".into(),
                        )),
                        false,
                    );
                };
                if let Err(err) = self.finish_control_focus_transition(
                    previous_active != Some(focused_id),
                    activate,
                    cx,
                ) {
                    return (Err(err), true);
                }
                let payload = serialize_cycle_result(
                    self.runtime.controller(),
                    &self.buddies.controller,
                    self.elapsed_ms(),
                    direction,
                    focused_id,
                    activate,
                );
                (Ok(payload), true)
            }
            ControlCommand::FocusNextAttention { activate } => {
                let has_attention = self
                    .runtime
                    .controller()
                    .sessions()
                    .iter()
                    .any(|session| session.status == SessionStatus::NeedsAttention);
                if !has_attention {
                    return (
                        Ok(serialize_attention_result(
                            self.runtime.controller(),
                            &self.buddies.controller,
                            self.elapsed_ms(),
                            None,
                            false,
                        )),
                        false,
                    );
                }
                if activate && let Err(err) = self.ensure_window_activatable(cx) {
                    return (Err(err), false);
                }
                let previous_active = self.runtime.controller().active_session_id();
                self.runtime.set_timestamp_ms(self.elapsed_ms());
                let focused_id = self.runtime.focus_next_attention_session();
                if let Some(id) = focused_id
                    && let Err(err) = self.finish_control_focus_transition(
                        previous_active != Some(id),
                        activate,
                        cx,
                    )
                {
                    return (Err(err), true);
                }
                let payload = serialize_attention_result(
                    self.runtime.controller(),
                    &self.buddies.controller,
                    self.elapsed_ms(),
                    focused_id,
                    activate,
                );
                (Ok(payload), focused_id.is_some())
            }
            ControlCommand::Activate => {
                if let Err(err) = self.activate_foreground_window(cx) {
                    return (Err(err), false);
                }
                self.pending_terminal_focus = true;
                let mut out = BTreeMap::new();
                out.insert("activated".into(), JsonValue::Bool(true));
                out.insert(
                    "active_session_id".into(),
                    match self.runtime.controller().active_session_id() {
                        Some(id) => session_id_to_json(id),
                        None => JsonValue::Null,
                    },
                );
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::ListTickets { state, repository } => (
                Ok(serialize_tickets_payload(
                    self.runtime.controller().tickets(),
                    state,
                    repository.as_ref(),
                )),
                false,
            ),
            ControlCommand::SetTicketFilter { filter } => {
                self.apply_ticket_filter(filter, cx);
                (
                    Ok(serialize_tickets_state_payload(
                        &self.build_tickets_state_snapshot(),
                    )),
                    true,
                )
            }
            ControlCommand::FocusTicket {
                ticket_id,
                activate,
            } => {
                let has_linked = self
                    .runtime
                    .controller()
                    .linked_sessions_by_ticket()
                    .contains_key(&ticket_id);
                if !has_linked {
                    return (
                        Err(ControlError::Core(CoreError::UnknownTicket(ticket_id))),
                        false,
                    );
                }
                if activate && let Err(err) = self.ensure_window_activatable(cx) {
                    return (Err(err), false);
                }
                let previous_active = self.runtime.controller().active_session_id();
                self.runtime.set_timestamp_ms(self.elapsed_ms());
                match self.runtime.focus_ticket_session(&ticket_id) {
                    Ok(target_id) => {
                        self.tickets.status_error = None;
                        self.finish_control_focus_transition(
                            previous_active != Some(target_id),
                            activate,
                            cx,
                        )
                        .map(|()| {
                            let mut out = BTreeMap::new();
                            out.insert("focused".into(), JsonValue::Bool(true));
                            out.insert(
                                "ticket_id".into(),
                                JsonValue::String(ticket_id.as_str().into()),
                            );
                            out.insert("active_session_id".into(), session_id_to_json(target_id));
                            out.insert("activated".into(), JsonValue::Bool(activate));
                            JsonValue::Object(out)
                        })
                        .map_or_else(|err| (Err(err), true), |payload| (Ok(payload), true))
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::OpenTicketLauncher { ticket_id } => {
                if self
                    .tickets
                    .dispatch_launcher
                    .as_ref()
                    .is_some_and(|launcher| launcher.launching)
                {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "dispatch launcher is currently launching".into(),
                        )),
                        false,
                    );
                }
                if let Some(&existing_session) = self
                    .runtime
                    .controller()
                    .linked_sessions_by_ticket()
                    .get(&ticket_id)
                {
                    return (
                        Err(ControlError::ExecutionFailed(format!(
                            "ticket {ticket_id} is already linked to active {existing_session}"
                        ))),
                        false,
                    );
                }
                let Some(record) = self
                    .tickets
                    .records
                    .iter()
                    .find(|candidate| candidate.id == ticket_id && candidate.is_open)
                    .cloned()
                else {
                    return (
                        Err(ControlError::Core(CoreError::UnknownTicket(ticket_id))),
                        false,
                    );
                };
                if let Err(err) = self.runtime.set_panel_visible(PanelSlot::Tickets, true) {
                    return (Err(ControlError::Core(err)), false);
                }
                self.sync_right_drawer_side_effects(cx);
                self.tickets
                    .open_dispatch_launcher(record, self.runtime.controller());
                (
                    Ok(serialize_dispatch_launcher_payload(
                        &self.build_dispatch_launcher_snapshot(),
                    )),
                    true,
                )
            }
            ControlCommand::SelectLauncherHost { host_id } => {
                let Some(launcher) = self.tickets.dispatch_launcher.as_ref() else {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "dispatch launcher is not open".into(),
                        )),
                        false,
                    );
                };
                if launcher.launching {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "dispatch launcher is currently launching".into(),
                        )),
                        false,
                    );
                }
                let Some(host_kind) = self
                    .runtime
                    .controller()
                    .hosts()
                    .iter()
                    .find(|host| host.id == host_id)
                    .map(|host| host.kind.clone())
                else {
                    return (
                        Err(ControlError::Core(CoreError::UnknownHost(host_id))),
                        false,
                    );
                };
                let repo_slug = launcher.ticket.repository.clone();
                let resolved_root = self
                    .tickets
                    .resolve_repo_root_for_host(&repo_slug, Some(&host_kind));
                if let Some(active_launcher) = self.tickets.dispatch_launcher.as_mut() {
                    active_launcher.selected_host_id = host_id;
                    active_launcher.repo_root = resolved_root;
                    active_launcher.error = None;
                    active_launcher.recompute_preview(&self.tickets.config.agents);
                }
                (
                    Ok(serialize_dispatch_launcher_payload(
                        &self.build_dispatch_launcher_snapshot(),
                    )),
                    true,
                )
            }
            ControlCommand::SelectLauncherAgent { agent } => {
                if !is_valid_agent_command(&agent) {
                    return (
                        Err(ControlError::InvalidParams {
                            tool: "select_launcher_agent".into(),
                            message: format!("invalid agent command `{agent}`"),
                        }),
                        false,
                    );
                }
                let Some(launcher) = self.tickets.dispatch_launcher.as_mut() else {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "dispatch launcher is not open".into(),
                        )),
                        false,
                    );
                };
                if launcher.launching {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "dispatch launcher is currently launching".into(),
                        )),
                        false,
                    );
                }
                launcher.selected_agent = agent;
                launcher.error = None;
                launcher.recompute_preview(&self.tickets.config.agents);
                (
                    Ok(serialize_dispatch_launcher_payload(
                        &self.build_dispatch_launcher_snapshot(),
                    )),
                    true,
                )
            }
            ControlCommand::CancelTicketLauncher => {
                let was_open = self.tickets.has_open_dispatch_launcher();
                self.tickets.cancel_dispatch();
                let mut out = BTreeMap::new();
                out.insert("open".into(), JsonValue::Bool(false));
                out.insert("was_open".into(), JsonValue::Bool(was_open));
                (Ok(JsonValue::Object(out)), was_open)
            }
            ControlCommand::CreateSession {
                host_id,
                title,
                working_directory,
                program,
                args,
                activate,
            } => {
                if activate && let Err(err) = self.ensure_window_activatable(cx) {
                    return (Err(err), false);
                }
                let target_host = host_id.unwrap_or_else(|| self.runtime.local_host_id().clone());
                let label_number = self.next_session_label_number;
                let session_title =
                    title.unwrap_or_else(|| format!("{target_host} #{label_number}"));
                let effective_args = match program.as_deref() {
                    Some(cmd) => self.tickets.config.agents.apply_skip_permissions_flag(
                        cmd,
                        args,
                        self.app_settings.dangerously_skip_permissions,
                    ),
                    None => args,
                };
                match self.runtime.spawn_session(
                    &target_host,
                    session_title.clone(),
                    program,
                    effective_args,
                    working_directory.clone(),
                ) {
                    Ok(session_id) => {
                        if &target_host != self.runtime.local_host_id() {
                            self.saved_remote_roster_hosts.insert(target_host.clone());
                        }
                        if let Some(next_number) = self.next_session_label_number.checked_add(1) {
                            self.next_session_label_number = next_number;
                        }
                        if let Err(err) = self.finish_control_focus_transition(true, activate, cx) {
                            return (Err(err), true);
                        }
                        let mut out = BTreeMap::new();
                        out.insert("session_id".into(), session_id_to_json(session_id));
                        out.insert("host_id".into(), JsonValue::String(target_host.to_string()));
                        out.insert("title".into(), JsonValue::String(session_title));
                        out.insert(
                            "working_directory".into(),
                            match working_directory {
                                Some(dir) => JsonValue::String(dir),
                                None => JsonValue::Null,
                            },
                        );
                        out.insert("activated".into(), JsonValue::Bool(activate));
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::CloseSession { session_id } => {
                let target_id = match resolve_target_session_id(
                    self.runtime.controller(),
                    session_id,
                    "no active session to close",
                ) {
                    Ok(id) => id,
                    Err(err) => return (Err(err), false),
                };
                match self.close_session_inner(target_id, cx) {
                    Ok(()) => (
                        Ok(serialize_close_result(self.runtime.controller(), target_id)),
                        true,
                    ),
                    Err(err) => (Err(ControlError::Core(err)), true),
                }
            }
            ControlCommand::SendKeys {
                session_id,
                text,
                keys,
                enter,
                bracketed_paste,
            } => {
                self.runtime.set_timestamp_ms(self.elapsed_ms());
                let target_was_active = session_id.is_none()
                    || self.runtime.controller().active_session_id() == session_id;
                match execute_send_keys(
                    &mut self.runtime,
                    session_id,
                    text,
                    &keys,
                    enter,
                    bracketed_paste,
                ) {
                    Ok(payload) => {
                        self.last_error = None;
                        self.snapshot_dirty = true;
                        if target_was_active {
                            self.terminal_selection.clear();
                        }
                        (Ok(payload), true)
                    }
                    Err(err) => (Err(err), false),
                }
            }
            ControlCommand::ReadTerminal { session_id } => {
                (execute_read_terminal(&mut self.runtime, session_id), false)
            }
            ControlCommand::DispatchTicket { .. }
            | ControlCommand::ConfirmTicketLauncher
            | ControlCommand::Quit => (
                Err(ControlError::ExecutionFailed(
                    "async control command must run on the async dispatcher".into(),
                )),
                false,
            ),
        }
    }

    /// Collects per-Host live connection statuses from `MultiHostSessionBackend` for `get_state`.
    fn build_host_connection_statuses(&self) -> BTreeMap<HostId, HostConnectionStatus> {
        let backend = self.runtime.session_backend();
        self.runtime
            .controller()
            .hosts()
            .iter()
            .map(|host| {
                let status = match host.kind {
                    HostKind::Local => HostConnectionStatus::Local,
                    HostKind::RemoteSsh { .. } => {
                        match backend.remote_connection_status(&host.id) {
                            Some(RemoteConnectionStatus::Connecting) => {
                                HostConnectionStatus::Connecting
                            }
                            Some(RemoteConnectionStatus::Connected) => {
                                HostConnectionStatus::Connected
                            }
                            Some(RemoteConnectionStatus::Reconnecting {
                                attempt,
                                last_error,
                            }) => HostConnectionStatus::Reconnecting {
                                attempt,
                                last_error,
                            },
                            Some(RemoteConnectionStatus::Disconnected) | None => {
                                HostConnectionStatus::Disconnected
                            }
                        }
                    }
                };
                (host.id.clone(), status)
            })
            .collect()
    }

    /// Projects the live `ArtifactPanelHost` metadata into a pure-Rust `ArtifactStateSnapshot`.
    fn build_artifact_state_snapshot(&self) -> ArtifactStateSnapshot {
        let active = self.artifact_panel.active_artifact();
        let title = active.map(|artifact| {
            self.artifact_panel
                .custom_title()
                .map_or_else(|| artifact.display_label(), ToOwned::to_owned)
        });
        let mut discovered = self.runtime.all_discovered_artifacts();
        discovered.truncate(MAX_CONTROL_STATE_DISCOVERED_ARTIFACTS);
        ArtifactStateSnapshot {
            open: active.is_some(),
            panel_visible: self
                .runtime
                .controller()
                .is_panel_visible(PanelSlot::Artifact),
            kind: active.map(owo_mux_core::ResolvedArtifact::kind),
            title,
            url: self.artifact_panel.active_url().map(ToOwned::to_owned),
            root_dir: active
                .and_then(|artifact| artifact.root_dir())
                .map(|path| path.to_string_lossy().into_owned()),
            entry_relative_path: active
                .and_then(|artifact| artifact.entry_relative_path())
                .map(ToOwned::to_owned),
            revision: self.artifact_panel.revision(),
            active_wasm_panel_id: self.active_wasm_panel_id.clone(),
            error: self.artifact_panel.error_message().map(ToOwned::to_owned),
            active_session_discovered_count: self.runtime.active_session_artifact_count(),
            total_discovered_count: self.runtime.total_discovered_artifact_count(),
            discovered,
        }
    }

    /// Projects the live Tickets Dispatch launcher state into a pure-Rust `DispatchLauncherSnapshot`.
    fn build_dispatch_launcher_snapshot(&self) -> DispatchLauncherSnapshot {
        let Some(launcher) = self.tickets.dispatch_launcher.as_ref() else {
            return DispatchLauncherSnapshot::default();
        };
        let (branch, worktree_path, preview_error) = match &launcher.cached_preview {
            Ok(plan) => (
                Some(plan.branch_name.clone()),
                Some(plan.worktree_path.clone()),
                None,
            ),
            Err(err) => (None, None, Some(err.clone())),
        };
        DispatchLauncherSnapshot {
            open: true,
            ticket_id: Some(launcher.ticket.id.clone()),
            ticket_title: Some(launcher.ticket.title.clone()),
            host_id: Some(launcher.selected_host_id.clone()),
            agent: Some(launcher.selected_agent.clone()),
            repo_root: launcher.repo_root.clone(),
            branch,
            worktree_path,
            preview_error,
            launching: launcher.launching,
            error: launcher.error.clone(),
        }
    }

    /// Projects the live `TicketsPanelState` into a pure-Rust `TicketsStateSnapshot`.
    fn build_tickets_state_snapshot(&self) -> TicketsStateSnapshot {
        let grouped = &self.tickets.cached_grouped;
        let visible_tickets = grouped
            .frontier
            .iter()
            .chain(grouped.active.iter())
            .chain(grouped.blocked.iter())
            .map(|ticket| {
                ticket
                    .record
                    .to_domain_ticket(ticket.state, ticket.linked_session_id)
            })
            .collect();
        let (sync_completed, sync_total, syncing_repo) = self.tickets.sync_phase.progress();
        TicketsStateSnapshot {
            filter: self.tickets.filter,
            current_repo: self.tickets.current_repo.clone(),
            watched_repos: self.tickets.watched_repos(),
            loading: self.tickets.loading,
            refresh_in_flight: self.tickets.refresh_in_flight,
            sync_phase: self.tickets.sync_phase.clone(),
            sync_completed,
            sync_total,
            syncing_repo: syncing_repo.cloned(),
            last_synced_at_ms: self.tickets.effective_last_synced_at_ms(),
            config_error: self.tickets.config_error.clone(),
            status_error: self.tickets.status_error.clone(),
            visible_tickets,
            frontier_count: grouped.frontier.len(),
            active_count: grouped.active.len(),
            blocked_count: grouped.blocked.len(),
            dispatch_launcher: self.build_dispatch_launcher_snapshot(),
        }
    }

    /// Validates and confirms the currently open Dispatch launcher asynchronously, replying over `reply`.
    fn execute_control_confirm_launcher(
        &mut self,
        reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
        timed_out: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(launcher) = self.tickets.dispatch_launcher.as_ref() else {
            let _ = reply.send(Err(ControlError::ExecutionFailed(
                "dispatch launcher is not open".into(),
            )));
            return false;
        };
        if launcher.launching {
            let _ = reply.send(Err(ControlError::ExecutionFailed(
                "dispatch launcher is already launching".into(),
            )));
            return false;
        }
        let plan = match &launcher.cached_preview {
            Ok(plan) => plan.clone(),
            Err(err) => {
                let _ = reply.send(Err(ControlError::ExecutionFailed(err.clone())));
                return false;
            }
        };
        if let Some(&existing_session) = self
            .runtime
            .controller()
            .linked_sessions_by_ticket()
            .get(&plan.ticket_id)
        {
            let _ = reply.send(Err(ControlError::ExecutionFailed(format!(
                "ticket {} is already linked to active {existing_session}",
                plan.ticket_id
            ))));
            return false;
        }
        if self.in_flight_dispatches.contains(&plan.ticket_id) {
            let _ = reply.send(Err(ControlError::ExecutionFailed(format!(
                "ticket {} already has a dispatch in progress",
                plan.ticket_id
            ))));
            return false;
        }
        let Some(host) = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .find(|candidate| candidate.id == plan.host_id)
            .cloned()
        else {
            let _ = reply.send(Err(ControlError::Core(CoreError::UnknownHost(
                plan.host_id,
            ))));
            return false;
        };

        if let Some(active_launcher) = self.tickets.dispatch_launcher.as_mut() {
            active_launcher.launching = true;
            active_launcher.error = None;
        }
        self.in_flight_dispatches.insert(plan.ticket_id.clone());
        let tracked_ticket_id = plan.ticket_id.clone();
        self.tickets.dispatch_generation = self.tickets.dispatch_generation.wrapping_add(1);
        let dispatch_generation = self.tickets.dispatch_generation;
        self.tickets.dispatch_task = None;

        cx.spawn(async move |this, cx| {
            let background_plan = plan.clone();
            let background_host = host.clone();
            let worktree_result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                prepare_worktree_for_host(&background_plan, &background_host)
            })
            .await;

            let update_outcome = this.update(cx, |shell, cx| {
                shell.in_flight_dispatches.remove(&tracked_ticket_id);
                if shell.tickets.dispatch_generation != dispatch_generation {
                    let _ = reply.send(Err(ControlError::ExecutionFailed(
                        "dispatch launcher was canceled while launching".into(),
                    )));
                    return;
                }
                if timed_out.load(Ordering::SeqCst) {
                    if let Some(active_launcher) = shell.tickets.dispatch_launcher.as_mut()
                        && active_launcher.ticket.id == plan.ticket_id
                    {
                        active_launcher.launching = false;
                    }
                    cx.notify();
                    return;
                }
                match worktree_result {
                    Ok(_) => match shell.finish_dispatched_session(&plan, &host, cx) {
                        Ok(session_id) => {
                            cx.notify();
                            let _ = reply.send(Ok(serialize_dispatch_result(session_id, &plan)));
                        }
                        Err(err) => {
                            if let Some(active_launcher) = shell.tickets.dispatch_launcher.as_mut()
                                && active_launcher.ticket.id == plan.ticket_id
                            {
                                active_launcher.launching = false;
                                active_launcher.error = Some(err.to_string());
                            }
                            cx.notify();
                            let _ = reply.send(Err(ControlError::Core(err)));
                        }
                    },
                    Err(err) => {
                        if let Some(active_launcher) = shell.tickets.dispatch_launcher.as_mut()
                            && active_launcher.ticket.id == plan.ticket_id
                        {
                            active_launcher.launching = false;
                            active_launcher.error = Some(err.to_string());
                        }
                        cx.notify();
                        let _ = reply.send(Err(ControlError::Core(err)));
                    }
                }
            });
            if update_outcome.is_err() {
                let _ = reply.send(Err(ControlError::ExecutionFailed(
                    "OwO Mux window closed during confirm_ticket_launcher".into(),
                )));
            }
        })
        .detach();
        true
    }

    /// Spawns and links a Session for a prepared worktree `DispatchPlan`, rolling back on link failure and claiming the issue asynchronously.
    fn finish_dispatched_session(
        &mut self,
        plan: &DispatchPlan,
        host: &Host,
        cx: &mut Context<Self>,
    ) -> Result<SessionId, CoreError> {
        if let Some(&existing) = self
            .runtime
            .controller()
            .linked_sessions_by_ticket()
            .get(&plan.ticket_id)
        {
            return Err(CoreError::backend(
                "dispatch ticket",
                format!(
                    "ticket {} is already linked to active {existing}",
                    plan.ticket_id
                ),
            ));
        }
        let login_shell = LocalPtySessionBackend::default_login_shell();
        let mut effective_plan = plan.clone();
        effective_plan.agent_args = self.tickets.config.agents.apply_skip_permissions_flag(
            &effective_plan.agent_profile,
            effective_plan.agent_args,
            self.app_settings.dangerously_skip_permissions,
        );
        let spawn_command = build_dispatch_spawn_command(&effective_plan, host, &login_shell);
        let session_id = self.runtime.spawn_session(
            &plan.host_id,
            plan.session_title.clone(),
            spawn_command.program,
            spawn_command.args,
            spawn_command.working_directory,
        )?;
        if let Some(canonical_profile_id) = self
            .tickets
            .config
            .agents
            .resolve_profile(&effective_plan.agent_profile)
            .map(|profile| profile.id.clone())
            && let Err(err) = self
                .runtime
                .set_session_agent_profile(session_id, Some(canonical_profile_id))
        {
            eprintln!("owo-mux failed to record agent profile for dispatched session: {err}");
        }
        if let Err(err) = self.runtime.link_session_to_ticket(
            session_id,
            plan.ticket_id.clone(),
            Some(plan.buddy_note.clone()),
        ) {
            // Roll back orphan session on link failure instead of leaving unlinked state (`RULE-025`).
            if let Err(close_err) = self.runtime.close_session(session_id) {
                eprintln!("owo-mux failed to roll back unlinked session {session_id}: {close_err}");
            }
            return Err(err);
        }

        if self
            .tickets
            .dispatch_launcher
            .as_ref()
            .is_some_and(|launcher| launcher.ticket.id == plan.ticket_id)
        {
            self.tickets.dispatch_launcher = None;
            self.tickets.dispatch_task = None;
        }
        let closed_detail_on_dispatch = if self.ticket_detail_modal.is_interactive() {
            self.ticket_detail_modal.close(self.elapsed_ms());
            if !self.window_is_active {
                self.ticket_detail_modal.snap_on_blur();
            }
            true
        } else {
            false
        };
        let closed_kanban_on_dispatch = if self.kanban_modal.is_interactive() {
            self.kanban_modal.start_close(self.elapsed_ms());
            if !self.window_is_active {
                self.kanban_modal.snap_on_blur();
            }
            true
        } else {
            false
        };
        if closed_detail_on_dispatch || closed_kanban_on_dispatch {
            self.sync_modal_webview_occlusion();
        }
        self.sync_active_session_repo(cx);
        self.sync_tickets_to_controller();
        self.last_error = None;
        self.snapshot_dirty = true;
        self.scroll_pixel_remainder = 0.0;
        self.pending_terminal_focus = true;
        self.user_switched_session = true;
        self.persist_sessions_now();
        if closed_detail_on_dispatch || closed_kanban_on_dispatch {
            self.reschedule_deadline_timer(cx);
        } else {
            self.reschedule_deadline_timer_if_sooner(cx);
        }

        // Claim the GitHub Issue asynchronously in a detached task so parallel dispatches never cancel each other.
        let source = self.tickets.source.clone();
        let claim_repo = plan.repository.clone();
        let claim_number = plan.issue_number;
        cx.spawn(async move |this, cx| {
            let claim_result = spawn_future_on_qos_queue(ThreadQosClass::Utility, async move {
                source.claim(&claim_repo, claim_number).await
            })
            .await;
            if let Err(err) = claim_result {
                let _ = this.update(cx, |shell, cx| {
                    shell.tickets.status_error = Some(format!("Claim failed: {err}"));
                    shell.reschedule_deadline_timer(cx);
                    cx.notify();
                });
            }
        })
        .detach();

        Ok(session_id)
    }

    /// Validates and executes an async MCP `dispatch_ticket` request on a `QOS_CLASS_UTILITY` libdispatch queue, replying over `reply`.
    fn execute_control_dispatch_ticket(
        &mut self,
        ticket_id: TicketId,
        host_id: Option<HostId>,
        agent: Option<String>,
        reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
        timed_out: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) {
        if let Some(&existing_session) = self
            .runtime
            .controller()
            .linked_sessions_by_ticket()
            .get(&ticket_id)
        {
            let _ = reply.send(Err(ControlError::ExecutionFailed(format!(
                "ticket {ticket_id} is already linked to active {existing_session}"
            ))));
            return;
        }
        if self.in_flight_dispatches.contains(&ticket_id) {
            let _ = reply.send(Err(ControlError::ExecutionFailed(format!(
                "ticket {ticket_id} already has a dispatch in progress"
            ))));
            return;
        }
        let Some(record) = self
            .tickets
            .records
            .iter()
            .find(|candidate| candidate.id == ticket_id && candidate.is_open)
            .cloned()
        else {
            let _ = reply.send(Err(ControlError::Core(CoreError::UnknownTicket(ticket_id))));
            return;
        };
        let host = match host_id {
            Some(explicit_id) => {
                let Some(found) = self
                    .runtime
                    .controller()
                    .hosts()
                    .iter()
                    .find(|candidate| candidate.id == explicit_id)
                    .cloned()
                else {
                    let _ =
                        reply.send(Err(ControlError::Core(CoreError::UnknownHost(explicit_id))));
                    return;
                };
                found
            }
            None => {
                let default_id = &self.tickets.config.default_host;
                let Some(found) = self
                    .runtime
                    .controller()
                    .hosts()
                    .iter()
                    .find(|candidate| &candidate.id == default_id)
                    .or_else(|| self.runtime.controller().hosts().first())
                    .cloned()
                else {
                    let _ = reply.send(Err(ControlError::Core(CoreError::UnknownHost(
                        default_id.clone(),
                    ))));
                    return;
                };
                found
            }
        };
        let Some(repo_root) = self
            .tickets
            .resolve_repo_root_for_host(&record.repository, Some(&host.kind))
        else {
            let _ = reply.send(Err(ControlError::ExecutionFailed(format!(
                "no local or configured repo path found for {} on host `{}`",
                record.repository, host.id
            ))));
            return;
        };
        let agent_command = agent.unwrap_or_else(|| self.tickets.resolved_default_agent());
        let plan = match plan_worktree_dispatch_with_registry(
            &DispatchRequest {
                ticket: record,
                host_id: host.id.clone(),
                repo_root,
                agent_command,
            },
            &self.tickets.config.agents,
            false,
        ) {
            Ok(plan) => plan,
            Err(err) => {
                let _ = reply.send(Err(ControlError::Core(err)));
                return;
            }
        };

        self.in_flight_dispatches.insert(plan.ticket_id.clone());
        let tracked_ticket_id = plan.ticket_id.clone();

        cx.spawn(async move |this, cx| {
            let background_plan = plan.clone();
            let background_host = host.clone();
            let worktree_result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                prepare_worktree_for_host(&background_plan, &background_host)
            })
            .await;

            let update_outcome = this.update(cx, |shell, cx| {
                shell.in_flight_dispatches.remove(&tracked_ticket_id);
                if timed_out.load(Ordering::SeqCst) {
                    // Caller already timed out; abort before spawning a Session or claiming the issue.
                    return;
                }
                match worktree_result {
                    Ok(_) => match shell.finish_dispatched_session(&plan, &host, cx) {
                        Ok(session_id) => {
                            cx.notify();
                            let _ = reply.send(Ok(serialize_dispatch_result(session_id, &plan)));
                        }
                        Err(err) => {
                            let _ = reply.send(Err(ControlError::Core(err)));
                        }
                    },
                    Err(err) => {
                        let _ = reply.send(Err(ControlError::Core(err)));
                    }
                }
            });
            if update_outcome.is_err() {
                let _ = reply.send(Err(ControlError::ExecutionFailed(
                    "OwO Mux window closed during dispatch_ticket".into(),
                )));
            }
        })
        .detach();
    }

    /// Spawns a new interactive login shell Session on the local Host and focuses it.
    pub(crate) fn spawn_new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let label_number = self.next_session_label_number;
        let title = format!("{} #{label_number}", default_shell_label());
        let result = self.runtime.spawn_local_session(title, None);
        self.finish_session_spawn(result, window, cx);
    }

    /// Spawns a new interactive Session on the active Session's Host when registered, or falls back to the local Host.
    pub(crate) fn spawn_new_session_on_active_or_default_host(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_host = crate::panels::resolve_default_spawn_host(self.runtime.controller());
        let local_host_id = self.runtime.local_host_id().clone();
        match target_host {
            Some(host_id) if host_id != local_host_id => {
                self.spawn_new_session_on_host(host_id, window, cx);
            }
            _ => self.spawn_new_session(window, cx),
        }
    }

    /// Spawns a new interactive Session on the specified `host_id` (local or remote SSH) and focuses it.
    pub(crate) fn spawn_new_session_on_host(
        &mut self,
        host_id: HostId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label_number = self.next_session_label_number;
        let title = format!("{host_id} #{label_number}");
        let result = self
            .runtime
            .spawn_session(&host_id, title, None, Vec::new(), None);
        self.finish_session_spawn(result, window, cx);
    }

    /// Completes UI bookkeeping after a Session spawn attempt, advancing the label counter and focusing the terminal on success or surfacing `last_error`.
    fn finish_session_spawn(
        &mut self,
        result: Result<SessionId, CoreError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar_rename = None;
        self.sidebar_context_menu = None;
        self.buddy_picker = None;
        self.ambient_sliver.set_picker_open(false);
        match result {
            Ok(session_id) => {
                if let Some(host_id) = self
                    .runtime
                    .controller()
                    .session(session_id)
                    .map(|session| session.host_id.clone())
                    && &host_id != self.runtime.local_host_id()
                {
                    self.saved_remote_roster_hosts.insert(host_id);
                }
                if let Some(next_number) = self.next_session_label_number.checked_add(1) {
                    self.next_session_label_number = next_number;
                }
                self.last_error = None;
                self.snapshot_dirty = true;
                self.scroll_pixel_remainder = 0.0;
                self.user_switched_session = true;
                self.persist_sessions_now();
                self.sync_active_session_repo(cx);
                self.sync_terminal_bridge(self.elapsed_ms());
                self.focus_handle.focus(window);
                self.reschedule_deadline_timer_if_sooner(cx);
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// Resets transient view state via `finish_session_focus_change`, clears terminal selection, and activates the window if requested (`RULE-027`).
    fn finish_control_focus_transition(
        &mut self,
        active_changed: bool,
        activate: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), ControlError> {
        self.pending_terminal_focus = true;
        self.terminal_selection.clear();
        self.finish_session_focus_change(active_changed, None, cx);
        if activate {
            self.activate_foreground_window(cx)?;
        }
        Ok(())
    }

    /// Closes `session_id`, prunes orphaned Buddy overrides, persists sessions, and refreshes Tickets Panel links and active repo state (`RULE-027`).
    fn close_session_inner(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        self.sidebar_rename = None;
        self.sidebar_context_menu = None;
        self.buddy_picker = None;
        self.sidebar_drag = None;
        self.ambient_sliver.set_picker_open(false);
        self.dismiss_artifact_hover_preview_internal();
        let cleared_confirm =
            clear_close_confirm_for_session(&mut self.close_confirm_modal, session_id);
        let was_active = self.runtime.controller().active_session_id() == Some(session_id);
        let local_host_id = self.runtime.local_host_id().clone();
        let closed_history_entry = capture_closed_session_history_entry(
            self.runtime.controller(),
            &self.buddies.controller,
            session_id,
            current_epoch_ms(),
            |id| {
                let is_remote = self
                    .runtime
                    .controller()
                    .session(id)
                    .is_some_and(|session| session.host_id != local_host_id);
                is_remote
                    .then(|| self.runtime.session_backend().session_tmux_pane_id(id))
                    .flatten()
            },
        );
        let closed_pane_info = self.runtime.session_backend().session_pane_info(session_id);
        let close_result = self.runtime.close_session(session_id);
        let removed_from_controller = self.runtime.controller().session(session_id).is_none();
        self.buddies
            .controller
            .prune_closed_sessions(self.runtime.controller().sessions());
        if removed_from_controller {
            if self.in_flight_artifact_probe_session == Some(session_id) {
                self.artifact_probe_generation = self.artifact_probe_generation.saturating_add(1);
                self.in_flight_artifact_probe_session = None;
                self.artifact_probe_task = None;
            }
            if let Some(entry) = closed_history_entry {
                self.record_closed_session_history(entry);
            }
            record_closed_remote_pane(
                &local_host_id,
                closed_pane_info,
                &mut self.dismissed_remote_panes,
                &mut self.saved_remote_roster_hosts,
                &mut self.unadopted_remote_panes,
            );
            self.live_saved_session_slots.remove(&session_id);
            if self.toasts.dismiss_for_session(session_id) {
                self.reschedule_deadline_timer(cx);
            }
            self.snapshot_dirty = true;
            self.scroll_pixel_remainder = 0.0;
            if was_active {
                self.terminal_selection.clear();
            }
            self.user_switched_session = true;
            self.persist_sessions_now();
            self.sync_active_session_repo(cx);
            self.sync_tickets_to_controller();
            if was_active
                && self
                    .runtime
                    .controller()
                    .is_panel_visible(PanelSlot::Artifact)
            {
                self.reconcile_active_session_artifacts(false, cx);
            }
            self.sync_terminal_bridge(self.elapsed_ms());
            if self.terminal_bridge.is_some() {
                self.reschedule_deadline_timer_if_sooner(cx);
            }
        }
        if cleared_confirm {
            self.sync_modal_webview_occlusion();
            self.reschedule_deadline_timer(cx);
        }
        match close_result {
            Ok(()) => {
                self.last_error = None;
                Ok(())
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                Err(err)
            }
        }
    }

    /// Dismisses transient popovers, context menus, active Sidebar drags, and inline rename state across the cockpit (`RULE-027`).
    fn dismiss_transient_overlays(&mut self) {
        self.sidebar_rename = None;
        self.sidebar_context_menu = None;
        self.buddy_picker = None;
        self.sidebar_drag = None;
        self.ambient_sliver.set_picker_open(false);
        self.terminal_selection.dismiss_context_menu();
        self.hovered_terminal_link = None;
        self.tickets.dismiss_runbook_popover();
        self.dismiss_artifact_hover_preview_internal();
    }

    /// Handles interactive UI requests to close `session_id` (Sidebar `×`, `⌘W`, or Sidebar context menu `Close`).
    ///
    /// Opens the centered confirmation modal when `app_settings.confirm_close_session` is enabled;
    /// otherwise closes `session_id` immediately. Programmatic `ControlCommand::CloseSession` calls
    /// `close_session_inner` directly and never blocks on this modal.
    pub(crate) fn close_session_by_id(&mut self, session_id: SessionId, cx: &mut Context<Self>) {
        let decision = {
            let session_info = self
                .runtime
                .controller()
                .session(session_id)
                .map(|session| (session.title.as_str(), session.host_id.as_str()));
            resolve_interactive_close_decision(
                self.app_settings.confirm_close_session,
                session_id,
                session_info,
            )
        };
        match decision {
            InteractiveCloseDecision::Prompt(modal) => {
                self.open_close_session_confirm(modal, cx);
            }
            InteractiveCloseDecision::CloseImmediately(target_id) => {
                let _ = self.close_session_inner(target_id, cx);
                cx.notify();
            }
            InteractiveCloseDecision::IgnoreMissing => {}
        }
    }

    /// Opens the centered confirmation modal, occluding native `WKWebView`s and dismissing transient popovers.
    fn open_close_session_confirm(
        &mut self,
        modal: CloseSessionConfirmModal,
        cx: &mut Context<Self>,
    ) {
        self.runtime.cancel_pending_prompt_edits();
        self.clear_system_monitor_state();
        self.session_tracker = None;
        self.dismiss_transient_overlays();
        self.terminal_selection.end_interaction();
        if self.right_drawer_resize.end_drag() {
            self.artifact_panel.invalidate_bounds();
        }
        self.close_confirm_modal = Some(modal);
        self.pending_terminal_focus = true;
        self.sync_modal_webview_occlusion();
        self.reschedule_deadline_timer(cx);
        cx.notify();
    }

    /// Dismisses the active Session close confirmation modal without closing the target Session.
    fn cancel_close_session_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_confirm_modal.take().is_some() {
            self.sync_modal_webview_occlusion();
            self.reschedule_deadline_timer(cx);
            self.focus_handle.focus(window);
            cx.notify();
        }
    }

    /// Confirms the active Session close modal, closing the target Session and restoring modal occlusion and focus.
    fn confirm_close_session_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(modal) = self.close_confirm_modal.take() else {
            return;
        };
        self.sync_modal_webview_occlusion();
        if self
            .runtime
            .controller()
            .session(modal.session_id)
            .is_some()
        {
            let _ = self.close_session_inner(modal.session_id, cx);
        }
        self.reschedule_deadline_timer(cx);
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Runs shared UI bookkeeping after focusing a Session, dismissing transient overlays and persisting only when active focus changed.
    fn finish_session_focus_change(
        &mut self,
        active_changed: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_transient_overlays();
        self.last_terminal_pointer_position = None;
        self.last_error = None;
        self.last_toasted_error = None;
        if let Some(active_id) = self.runtime.controller().active_session_id()
            && self.toasts.dismiss_for_session(active_id)
        {
            self.reschedule_deadline_timer(cx);
        }
        self.snapshot_dirty = true;
        self.scroll_pixel_remainder = 0.0;
        self.user_switched_session = true;
        if active_changed {
            self.persist_sessions_now();
            if self
                .runtime
                .controller()
                .is_panel_visible(PanelSlot::Artifact)
            {
                self.reconcile_active_session_artifacts(false, cx);
            }
        }
        self.sync_active_session_repo(cx);
        self.sync_terminal_bridge(self.elapsed_ms());
        if self.terminal_bridge.is_some() {
            self.reschedule_deadline_timer_if_sooner(cx);
        }
        if let Some(window) = window {
            self.focus_handle.focus(window);
        }
    }

    /// Focuses `session_id`, marks the terminal snapshot dirty, syncs the active repository, and returns keyboard focus to the terminal.
    pub(crate) fn focus_session_by_id(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_active = self.runtime.controller().active_session_id();
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        if let Err(err) = self.runtime.focus_session(session_id) {
            self.sidebar_rename = None;
            self.sidebar_context_menu = None;
            self.buddy_picker = None;
            self.last_error = Some(err.to_string());
        } else {
            self.finish_session_focus_change(previous_active != Some(session_id), Some(window), cx);
        }
        cx.notify();
    }

    /// Assigns a newly spawned Session into `folder_id` and expands that folder, logging any controller error (`RULE-027`).
    fn attach_spawned_session_to_folder(&mut self, session_id: SessionId, folder_id: &str) {
        if let Err(err) = self.runtime.set_session_folder(session_id, Some(folder_id)) {
            eprintln!("owo-mux failed to assign spawned session to folder {folder_id}: {err}");
        } else if let Err(err) = self.runtime.set_folder_collapsed(folder_id, false) {
            eprintln!("owo-mux failed to expand folder {folder_id}: {err}");
        }
    }

    /// Spawns a new interactive Session on the active/default Host and assigns it directly into `folder_id`.
    pub(crate) fn spawn_new_session_in_folder(
        &mut self,
        folder_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.runtime.controller().folder(folder_id).is_none() {
            return;
        }
        let target_host = crate::panels::resolve_default_spawn_host(self.runtime.controller());
        let local_host_id = self.runtime.local_host_id().clone();
        let label_number = self.next_session_label_number;
        let result = match target_host {
            Some(host_id) if host_id != local_host_id => {
                let title = format!("{host_id} #{label_number}");
                self.runtime
                    .spawn_session(&host_id, title, None, Vec::new(), None)
            }
            _ => {
                let title = format!("{} #{label_number}", default_shell_label());
                self.runtime.spawn_local_session(title, None)
            }
        };
        if let Ok(session_id) = result {
            self.attach_spawned_session_to_folder(session_id, folder_id);
        }
        self.finish_session_spawn(result, window, cx);
    }

    /// Spawns a new coding agent Session from `[agents.<profile_id>]` on the active/default Host
    /// through the login-shell `PATH`-bootstrapped wrapper, optionally assigning it directly into `folder_id`,
    /// recording its canonical `agent_profile`, and persisting `sessions.json`.
    pub(crate) fn spawn_new_agent_session(
        &mut self,
        profile_id: &str,
        folder_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(target_folder_id) = folder_id
            && self.runtime.controller().folder(target_folder_id).is_none()
        {
            return;
        }
        let target_host_id = crate::panels::resolve_default_spawn_host(self.runtime.controller())
            .unwrap_or_else(|| self.runtime.local_host_id().clone());
        let Some(target_host) = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .find(|host| host.id == target_host_id)
            .cloned()
        else {
            self.last_error = Some(format!("unknown host `{target_host_id}`"));
            cx.notify();
            return;
        };
        let login_shell = LocalPtySessionBackend::default_login_shell();
        let Some((canonical_profile_id, spawn_command)) = resolve_agent_profile_spawn_command(
            &self.tickets.config.agents,
            profile_id,
            self.app_settings.dangerously_skip_permissions,
            None,
            &target_host,
            &login_shell,
        ) else {
            self.last_error = Some(format!("unknown agent profile `{profile_id}`"));
            cx.notify();
            return;
        };
        let label_number = self.next_session_label_number;
        let title = if spawn_command.program.is_none() {
            format!("{} #{label_number}", default_shell_label())
        } else {
            format!("{canonical_profile_id} #{label_number}")
        };
        let result = self.runtime.spawn_session(
            &target_host.id,
            title,
            spawn_command.program,
            spawn_command.args,
            spawn_command.working_directory,
        );
        if let Ok(session_id) = result {
            if let Err(err) = self
                .runtime
                .set_session_agent_profile(session_id, Some(canonical_profile_id))
            {
                eprintln!("owo-mux failed to record agent profile for spawned session: {err}");
            }
            if let Some(target_folder_id) = folder_id {
                self.attach_spawned_session_to_folder(session_id, target_folder_id);
            }
        }
        self.finish_session_spawn(result, window, cx);
    }

    /// Focuses `session_id` on single left mouse-down in the Left Sessions Sidebar (Expanded or Condensed)
    /// and arms a threshold-gated drag-reorder/drag-to-folder interaction when reordering or folders are available.
    pub(crate) fn handle_sidebar_session_mouse_down(
        &mut self,
        session_id: SessionId,
        source_index: usize,
        press_y_px: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_session_by_id(session_id, window, cx);
        let controller = self.runtime.controller();
        let sessions = controller.sessions();
        let can_drag = sessions.len() > 1 || !controller.folders().is_empty();
        if can_drag
            && let Some(resolved_index) = sessions
                .get(source_index)
                .filter(|session| session.id == session_id)
                .map(|_| source_index)
                .or_else(|| sessions.iter().position(|session| session.id == session_id))
        {
            self.sidebar_drag =
                SessionDragReorderState::begin(session_id, resolved_index, press_y_px);
        }
    }

    /// Handles left mouse-down on a Sidebar folder header or Condensed folder tile.
    ///
    /// Ignores presses while that folder is currently inline-renaming, arms threshold-gated
    /// folder drag-reordering when multiple folders exist (deferring collapse/expand toggle to
    /// sub-threshold mouse-up), or toggles collapse immediately when only one folder exists.
    pub(crate) fn handle_sidebar_folder_mouse_down(
        &mut self,
        folder_id: &str,
        press_y_px: f32,
        cx: &mut Context<Self>,
    ) {
        let is_renaming_this_folder = self.sidebar_rename.as_ref().is_some_and(|rename| {
            matches!(
                rename.target(),
                SidebarRenameTarget::Folder(target_id) if target_id == folder_id
            )
        });
        if is_renaming_this_folder {
            return;
        }
        let folders = self.runtime.controller().folders();
        let Some(source_index) = folders.iter().position(|folder| folder.id == folder_id) else {
            return;
        };
        if folders.len() > 1
            && let Some(drag) =
                SessionDragReorderState::begin_folder(folder_id, source_index, press_y_px)
        {
            self.dismiss_transient_overlays();
            self.sidebar_drag = Some(drag);
            cx.notify();
        } else {
            self.toggle_folder_collapsed(folder_id, cx);
        }
    }

    /// Enters inline rename mode on `session_id`'s Sidebar row, auto-expanding a Condensed Sidebar first
    /// so the inline editor is visible and focusing the shell so all keystrokes stay out of the PTY.
    pub(crate) fn start_session_rename(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(current_title) = self
            .runtime
            .controller()
            .session(session_id)
            .map(|session| session.title.clone())
        else {
            return;
        };
        if self.sidebar_mode != SidebarMode::Expanded
            && !self.set_sidebar_mode(SidebarMode::Expanded, cx)
        {
            cx.notify();
            return;
        }
        self.dismiss_transient_overlays();
        self.sidebar_rename = Some(InlineSidebarRename::for_session(session_id, &current_title));
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Enters inline rename mode on `folder_id`'s Sidebar header, auto-expanding a Condensed Sidebar first
    /// so the inline editor is visible and focusing the shell so all keystrokes stay out of the PTY.
    pub(crate) fn start_folder_rename(
        &mut self,
        folder_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(current_name) = self
            .runtime
            .controller()
            .folder(folder_id)
            .map(|folder| folder.name.clone())
        else {
            return;
        };
        if self.sidebar_mode != SidebarMode::Expanded
            && !self.set_sidebar_mode(SidebarMode::Expanded, cx)
        {
            cx.notify();
            return;
        }
        self.dismiss_transient_overlays();
        self.sidebar_rename = Some(InlineSidebarRename::for_folder(folder_id, &current_name));
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Creates a new Sidebar Session folder with `DEFAULT_NEW_FOLDER_NAME`, persists `sessions.json`, and opens inline rename on it.
    pub(crate) fn create_folder_and_start_rename(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_transient_overlays();
        match self.runtime.create_folder(DEFAULT_NEW_FOLDER_NAME) {
            Ok(folder) => {
                self.last_error = None;
                self.persist_sessions_now();
                self.start_folder_rename(&folder.id, window, cx);
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    /// Creates a new Sidebar Session folder containing `session_id`, persists `sessions.json`, and opens inline rename on it.
    pub(crate) fn create_folder_with_session_and_start_rename(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.runtime.controller().session(session_id).is_none() {
            return;
        }
        self.dismiss_transient_overlays();
        match self.runtime.create_folder(DEFAULT_NEW_FOLDER_NAME) {
            Ok(folder) => {
                if let Err(err) = self
                    .runtime
                    .set_session_folder(session_id, Some(&folder.id))
                {
                    self.last_error = Some(err.to_string());
                    cx.notify();
                    return;
                }
                self.last_error = None;
                self.persist_sessions_now();
                self.start_folder_rename(&folder.id, window, cx);
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    /// Toggles the collapsed state of `folder_id` and persists `sessions.json`.
    pub(crate) fn toggle_folder_collapsed(&mut self, folder_id: &str, cx: &mut Context<Self>) {
        self.dismiss_transient_overlays();
        match self.runtime.toggle_folder_collapsed(folder_id) {
            Ok(_) => {
                self.last_error = None;
                self.persist_sessions_now();
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// Moves `session_id` into `folder_id` (expanding that folder) or back to root (`None`) and persists `sessions.json`.
    pub(crate) fn move_session_to_folder(
        &mut self,
        session_id: SessionId,
        folder_id: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_transient_overlays();
        match self.runtime.set_session_folder(session_id, folder_id) {
            Ok(changed) => {
                let expanded_changed = if let Some(target_folder_id) = folder_id {
                    match self.runtime.set_folder_collapsed(target_folder_id, false) {
                        Ok(expanded) => expanded,
                        Err(err) => {
                            eprintln!("owo-mux failed to expand folder {target_folder_id}: {err}");
                            false
                        }
                    }
                } else {
                    false
                };
                self.last_error = None;
                if changed || expanded_changed {
                    self.persist_sessions_now();
                }
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// Deletes `folder_id` and moves all child Sessions back to root without closing any Session, then persists `sessions.json`.
    pub(crate) fn ungroup_folder(&mut self, folder_id: &str, cx: &mut Context<Self>) {
        self.dismiss_transient_overlays();
        match self.runtime.delete_folder(folder_id) {
            Ok(_) => {
                self.last_error = None;
                self.persist_sessions_now();
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// Restores keyboard focus and clears full selection inside the active inline rename field when clicked.
    pub(crate) fn focus_inline_rename_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window);
        if let Some(rename) = self.sidebar_rename.as_mut()
            && rename.is_all_selected()
        {
            rename.move_end();
            cx.notify();
        }
    }

    /// Opens the floating right-click context menu anchored to `position` for `target` (`PanelBackground`, `Folder`, or `Session`).
    pub(crate) fn open_sidebar_context_menu(
        &mut self,
        target: SidebarContextMenuTarget,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_valid = match &target {
            SidebarContextMenuTarget::PanelBackground => true,
            SidebarContextMenuTarget::Session(session_id) => {
                self.runtime.controller().session(*session_id).is_some()
            }
            SidebarContextMenuTarget::Folder(folder_id) => {
                self.runtime.controller().folder(folder_id).is_some()
            }
        };
        if !target_valid {
            return;
        }
        self.dismiss_transient_overlays();
        self.sidebar_context_menu = Some((target, position));
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Opens or toggles the floating Buddy character picker beside `session_id`'s Sidebar row.
    ///
    /// No-ops if `session_id` no longer exists; otherwise dismisses sibling transient overlays
    /// (inline rename, context menus, ambient picker), focuses the shell
    /// so `Escape` and keyboard guards intercept input cleanly, and toggles `buddy_picker`.
    pub(crate) fn toggle_buddy_character_picker(
        &mut self,
        session_id: SessionId,
        anchor_y_px: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.runtime.controller().session(session_id).is_none() {
            return;
        }
        self.sidebar_rename = None;
        self.sidebar_context_menu = None;
        self.sidebar_drag = None;
        self.ambient_sliver.set_picker_open(false);
        self.terminal_selection.dismiss_context_menu();
        self.hovered_terminal_link = None;
        self.tickets.dismiss_runbook_popover();
        self.dismiss_artifact_hover_preview_internal();
        let initial_pack = active_builtin_icon_for_session(
            self.runtime.controller(),
            &self.buddies.controller,
            session_id,
        )
        .map_or_else(|| self.buddies.controller.active_pack(), BuddyIconId::pack);
        let initial_local_pack_id = self
            .buddies
            .controller
            .custom_character_override_id(session_id)
            .and_then(parse_local_pack_character_id)
            .map(|(pack_id, _)| pack_id)
            .or_else(|| {
                (!self.buddies.controller.has_sprite_override(session_id))
                    .then(|| self.buddies.controller.active_local_pack_id())
                    .flatten()
            })
            .filter(|pack_id| self.local_buddy_packs.iter().any(|p| p.id() == *pack_id))
            .map(str::to_string);
        let _opened = toggle_buddy_character_picker_with_local_pack(
            &mut self.buddy_picker,
            session_id,
            anchor_y_px,
            initial_pack,
            initial_local_pack_id,
        );
        self.reschedule_deadline_timer_if_sooner(cx);
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Resolves a standalone custom Buddy or unlocked local-pack character by ID (`RULE-027`).
    fn resolve_custom_or_pack_character(&self, id: &str) -> Option<Arc<CustomBuddyCharacter>> {
        resolve_buddy_character_by_id(&self.custom_buddy_characters, &self.local_buddy_packs, id)
    }

    /// Reloads local Buddy sprite packs from `assets/packs/` under the current unlock flag.
    fn reload_local_buddy_packs(&mut self) {
        if let Err(err) = self.assets.reload_packs() {
            eprintln!("owo-mux failed to reload local buddy packs: {err}");
        }
        self.local_buddy_packs = decode_visible_local_buddy_packs(
            &self.assets,
            self.app_settings.easter_egg_packs_unlocked,
        );
    }

    /// Handles a click on the `"Choose Character"` or `"BUDDY ICON PACK"` header for the 8-fast-click Easter egg unlock.
    pub(crate) fn handle_easter_egg_header_click(&mut self, cx: &mut Context<Self>) {
        let now_ms = self.elapsed_ms();
        let previous_packs = self.local_buddy_packs.clone();
        let outcome = apply_easter_egg_click_state(
            &mut self.easter_egg_clicks,
            &mut self.app_settings,
            now_ms,
        );
        match outcome {
            EasterEggHeaderOutcome::InProgress => {}
            EasterEggHeaderOutcome::NewlyUnlocked => {
                self.persist_settings_now();
                self.reload_local_buddy_packs();
                if let Some(first_hidden) = self
                    .local_buddy_packs
                    .iter()
                    .find(|pack| pack.hidden())
                    .cloned()
                {
                    let _ =
                        select_buddy_picker_local_pack(&mut self.buddy_picker, first_hidden.id());
                    let _ = self.push_toast(
                        ToastRequest::new(ToastKind::Info, "Secret character pack unlocked!")
                            .with_body(format!(
                                "{} is now available in Choose Character and Settings.",
                                first_hidden.label()
                            )),
                        cx,
                    );
                } else {
                    let _ = self.push_toast(
                        ToastRequest::new(ToastKind::Info, "Secret character packs unlocked!")
                            .with_body(
                                "Install local sprite packs in ~/Library/Application Support/owo-mux/assets/packs/<pack-id>/.",
                            ),
                        cx,
                    );
                }
                self.reschedule_deadline_timer_if_sooner(cx);
                cx.notify();
            }
            EasterEggHeaderOutcome::AlreadyUnlocked => {
                self.reload_local_buddy_packs();
                if self.local_buddy_packs != previous_packs {
                    self.reschedule_deadline_timer_if_sooner(cx);
                    cx.notify();
                }
            }
        }
    }

    /// Switches the preview pack tab inside the open Buddy character picker without closing it.
    pub(crate) fn select_buddy_picker_pack(&mut self, pack: IconPackId, cx: &mut Context<Self>) {
        if select_buddy_picker_pack(&mut self.buddy_picker, pack) {
            self.reschedule_deadline_timer_if_sooner(cx);
            cx.notify();
        }
    }

    /// Switches the open Buddy character picker to an unlocked local Buddy pack tab without closing it.
    pub(crate) fn select_buddy_picker_local_pack(&mut self, pack_id: &str, cx: &mut Context<Self>) {
        if select_buddy_picker_local_pack(&mut self.buddy_picker, pack_id) {
            self.reschedule_deadline_timer_if_sooner(cx);
            cx.notify();
        }
    }

    /// Switches the open Buddy character picker to the saved Custom Buddy tab without closing it.
    pub(crate) fn select_buddy_picker_custom_tab(&mut self, cx: &mut Context<Self>) {
        if select_buddy_picker_custom_tab(&mut self.buddy_picker) {
            self.reschedule_deadline_timer_if_sooner(cx);
            cx.notify();
        }
    }

    /// Applies an unlocked local Buddy pack workspace-wide to non-overridden Sessions without clearing overrides.
    pub(crate) fn set_active_local_pack(&mut self, pack_id: &str, cx: &mut Context<Self>) {
        let Some(pack) = self
            .local_buddy_packs
            .iter()
            .find(|pack| pack.id() == pack_id)
            .cloned()
        else {
            return;
        };
        if self.buddies.controller.active_local_pack_id() == Some(pack_id)
            && self.buddies.controller.active_custom_buddy().is_none()
        {
            return;
        }
        self.buddies.controller.set_active_local_pack(Some(pack));
        if let Some(picker) = self.buddy_picker.as_mut() {
            picker.custom_tab_selected = false;
            picker.selected_local_pack_id = Some(pack_id.to_string());
        }
        self.persist_asset_selections_now();
        self.persist_sessions_now();
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();
    }

    /// Applies an unlocked local Buddy pack workspace-wide and clears every per-Session sprite override.
    pub(crate) fn apply_local_pack_to_all(&mut self, pack_id: &str, cx: &mut Context<Self>) {
        let Some(pack) = self
            .local_buddy_packs
            .iter()
            .find(|pack| pack.id() == pack_id)
            .cloned()
        else {
            return;
        };
        self.buddies.controller.set_active_local_pack(Some(pack));
        self.buddies.controller.clear_all_sprite_overrides();
        for (_, pending) in &mut self.pending_remote_sessions {
            pending.buddy_icon = None;
            pending.buddy_species = None;
            pending.custom_buddy_id = None;
        }
        if let Some(picker) = self.buddy_picker.as_mut() {
            picker.custom_tab_selected = false;
            picker.selected_local_pack_id = Some(pack_id.to_string());
        }
        self.persist_asset_selections_now();
        self.persist_sessions_now();
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();
    }

    /// Applies a saved custom Buddy character workspace-wide to all Sessions, closes the picker, and persists selection.
    pub(crate) fn apply_custom_buddy_to_all(
        &mut self,
        buddy_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(character) = self.resolve_custom_or_pack_character(buddy_id) {
            self.buddies.controller.clear_all_sprite_overrides();
            self.buddies
                .controller
                .set_active_custom_buddy(Some(character));
            self.buddy_picker = None;
            self.last_error = None;
            self.persist_asset_selections_now();
            self.persist_sessions_now();
            self.reschedule_deadline_timer_if_sooner(cx);
        } else {
            self.last_error = Some(format!("custom buddy `{buddy_id}` not found"));
        }
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Switches the workspace-wide active Icon Pack live, immediately re-skinning all non-overridden Sessions.
    pub(crate) fn set_active_icon_pack(&mut self, pack: IconPackId, cx: &mut Context<Self>) {
        if self.buddies.controller.active_pack() == pack
            && self.app_settings.icon_pack == pack
            && self.buddies.controller.active_custom_buddy().is_none()
            && self.buddies.controller.active_local_pack().is_none()
        {
            return;
        }
        self.buddies.controller.set_active_pack(pack);
        self.app_settings.icon_pack = pack;
        if let Some(picker) = self.buddy_picker.as_mut() {
            picker.selected_pack = pack;
            picker.custom_tab_selected = false;
            picker.selected_local_pack_id = None;
        }
        self.persist_settings_now();
        self.persist_asset_selections_now();
        self.persist_sessions_now();
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();
    }

    /// Switches the workspace-wide active Icon Pack and clears every per-Session sprite override
    /// so all open Sessions immediately display `pack` while preserving custom Buddy notes.
    pub(crate) fn apply_icon_pack_to_all(&mut self, pack: IconPackId, cx: &mut Context<Self>) {
        let had_custom_workspace = self.buddies.controller.active_custom_buddy().is_some()
            || self.buddies.controller.active_local_pack().is_some();
        if !apply_icon_pack_to_all_state(
            &mut self.buddies.controller,
            &mut self.app_settings,
            &mut self.buddy_picker,
            &mut self.pending_remote_sessions,
            pack,
        ) && !had_custom_workspace
        {
            return;
        }
        if had_custom_workspace {
            self.buddies.controller.set_active_pack(pack);
            self.buddies.controller.clear_all_sprite_overrides();
        }
        self.persist_settings_now();
        self.persist_asset_selections_now();
        self.persist_sessions_now();
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();
    }

    /// Returns `true` when the single-instance native macOS Settings window is currently alive in `cx`,
    /// pruning stale handle and `CGWindowID` cells if it closed out-of-band.
    fn is_settings_window_open(&self, cx: &App) -> bool {
        let Some(handle) = self.settings_slot.get() else {
            self.settings_window_id.set(None);
            return false;
        };
        if cx.windows().contains(&handle.into()) {
            true
        } else {
            self.settings_slot.set(None);
            self.settings_window_id.set(None);
            false
        }
    }

    /// Projects current live cockpit settings and ambient bar state into a `SettingsStateSnapshot` (`RULE-027`).
    fn settings_state_snapshot(&self) -> SettingsStateSnapshot {
        let snapshot = self.settings_snapshot();
        SettingsStateSnapshot {
            theme_preset: snapshot.theme_preset,
            custom_palette_id: snapshot.custom_palette_id,
            attention_color: snapshot.attention_color,
            effective_attention_color: snapshot.theme_colors.status_attention,
            icon_pack: snapshot.icon_pack,
            active_custom_buddy_id: self
                .buddies
                .controller
                .active_custom_buddy_id()
                .map(str::to_string),
            show_inline_buddies: snapshot.show_inline_buddies,
            default_sidebar_mode: snapshot.default_sidebar_mode,
            terminal_font_size_px: snapshot.terminal_font_size_px,
            terminal: snapshot.terminal,
            ambient_visible: snapshot.ambient_visible,
            ambient_preset: snapshot.ambient_preset,
            custom_ambient_id: snapshot.custom_ambient_id,
            dangerously_skip_permissions: snapshot.dangerously_skip_permissions,
            confirm_close_session: snapshot.confirm_close_session,
            keep_alive_enabled: snapshot.keep_alive_enabled,
            notifications: snapshot.notifications,
            status_bar: snapshot.status_bar,
            session_override_count: snapshot.session_override_count,
        }
    }

    /// Returns the most recently requested Settings window tab, if any.
    #[allow(dead_code)]
    pub(crate) fn requested_settings_tab(&self) -> Option<SettingsTab> {
        self.requested_settings_tab
    }

    /// Consumes and returns any pending Settings window tab requested via control navigation.
    #[allow(dead_code)]
    pub(crate) fn take_requested_settings_tab(&mut self) -> Option<SettingsTab> {
        self.requested_settings_tab.take()
    }

    /// Projects current open overlays, modals, Sidebar mode, and right-drawer tab into a `UiStateSnapshot` (`RULE-027`).
    fn ui_state_snapshot(&self, cx: &App) -> UiStateSnapshot {
        let settings_open = self.is_settings_window_open(cx);
        let settings_tab = if settings_open {
            self.settings_slot
                .get()
                .and_then(|handle| handle.read_with(cx, |view, _| view.active_tab()).ok())
                .or(self.requested_settings_tab)
                .or(Some(SettingsTab::Appearance))
        } else {
            None
        };
        UiStateSnapshot {
            settings_open,
            settings_tab,
            kanban_open: self.kanban_modal.is_visible(),
            ticket_detail_id: if self.ticket_detail_modal.is_visible() {
                self.ticket_detail_modal.ticket_id.clone()
            } else {
                None
            },
            command_palette_open: self.command_palette.is_some(),
            icon_picker_open: self.buddy_picker.is_some(),
            ambient_picker_open: self.ambient_sliver.is_picker_open(),
            system_monitor_open: self.system_monitor.is_some(),
            session_tracker_open: self.session_tracker.is_some(),
            runbook_popover_ticket_id: self
                .tickets
                .active_runbook_popover_ticket_id()
                .cloned(),
            sidebar_mode: self.sidebar_mode,
            right_tab: self.runtime.controller().active_right_drawer_tab(),
        }
    }

    /// Captures the target GPUI window in-process via macOS Metal (`CAMetalLayer`) outside any active `AppCell` borrow
    /// and writes the resulting PNG atomically with `0o600` permissions (`PROG-064`).
    fn execute_control_capture_screenshot(
        &mut self,
        window_target: ScreenshotWindow,
        open: bool,
        output: Option<String>,
        reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
        timed_out: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) {
        let main_window_handle = self.window_handle;
        let settings_slot = Rc::clone(&self.settings_slot);
        let settings_window_id = Rc::clone(&self.settings_window_id);
        cx.spawn(async move |this, cx| {
            if timed_out.load(Ordering::SeqCst) {
                return;
            }
            let resolved_path = match control_socket::plan_screenshot_output_path(
                window_target,
                output.as_deref(),
            ) {
                Ok(path) => path,
                Err(err) => {
                    let _ = reply.send(Err(err));
                    return;
                }
            };

            let mut opened_settings_now = false;
            if window_target == ScreenshotWindow::Settings {
                let needs_open =
                    match this.update(cx, |shell, cx| !shell.is_settings_window_open(cx)) {
                        Ok(needs) => needs,
                        Err(err) => {
                            let _ = reply.send(Err(ControlError::ExecutionFailed(format!(
                                "cockpit shell unavailable during screenshot capture: {err}"
                            ))));
                            return;
                        }
                    };
                if needs_open {
                    if !open {
                        let _ = reply.send(Err(ControlError::ExecutionFailed(
                            "Settings window is not open; pass `--open` (or `open: true`) or run `owo-mux ctl ui settings open` first".into(),
                        )));
                        return;
                    }
                    let _ = cx.update(|cx| {
                        if let Some(cockpit) = this.upgrade() {
                            settings_window::open_or_focus_settings_window(
                                &cockpit,
                                &settings_slot,
                                &settings_window_id,
                                cx,
                            );
                        }
                    });
                    opened_settings_now = true;
                }
            }

            if opened_settings_now {
                cx.background_executor()
                    .timer(SETTINGS_CAPTURE_READY_DELAY)
                    .await;
                if timed_out.load(Ordering::SeqCst) {
                    return;
                }
            }

            let target_info: Result<(*mut std::ffi::c_void, Option<u32>), ControlError> = cx
                .update(|cx| {
                    let target_handle: AnyWindowHandle = match window_target {
                        ScreenshotWindow::Main => main_window_handle,
                        ScreenshotWindow::Settings => {
                            settings_slot.get().map(Into::into).ok_or_else(|| {
                                ControlError::ExecutionFailed(
                                    "Settings window is unavailable for capture".into(),
                                )
                            })?
                        }
                    };
                    let inner = target_handle
                        .update(cx, |_, window, _| {
                            window.refresh();
                            let ns_view = macos_capture::extract_ns_view_ptr(window)?;
                            let cg_window_id = macos_window::cg_window_id_from_window(window);
                            Ok::<_, CoreError>((ns_view, cg_window_id))
                        })
                        .map_err(|err| {
                            ControlError::ExecutionFailed(format!(
                                "failed to access `{}` window for capture: {err}",
                                window_target.as_str()
                            ))
                        })?;
                    inner.map_err(ControlError::Core)
                })
                .unwrap_or_else(|err| {
                    Err(ControlError::ExecutionFailed(format!(
                        "GPUI app context unavailable during screenshot capture: {err}"
                    )))
                });

            let result = match target_info {
                Ok((ns_view, cg_window_id)) => match macos_capture::capture_ns_view_png(ns_view) {
                    Ok(captured) => control_socket::write_captured_png_atomically(
                        &resolved_path,
                        &captured.png_bytes,
                    )
                    .map(|bytes| {
                        let mut out = BTreeMap::new();
                        out.insert(
                            "window".into(),
                            JsonValue::String(window_target.as_str().into()),
                        );
                        out.insert(
                            "window_id".into(),
                            cg_window_id
                                .map(|id| JsonValue::Integer(i64::from(id)))
                                .unwrap_or(JsonValue::Null),
                        );
                        out.insert(
                            "path".into(),
                            JsonValue::String(resolved_path.path.display().to_string()),
                        );
                        out.insert(
                            "bytes".into(),
                            JsonValue::Integer(i64::try_from(bytes).unwrap_or(i64::MAX)),
                        );
                        out.insert(
                            "width".into(),
                            JsonValue::Integer(i64::from(captured.width)),
                        );
                        out.insert(
                            "height".into(),
                            JsonValue::Integer(i64::from(captured.height)),
                        );
                        out.insert("backend".into(), JsonValue::String("metal".into()));
                        JsonValue::Object(out)
                    }),
                    Err(err) => Err(ControlError::Core(err)),
                },
                Err(err) => Err(err),
            };
            let _ = reply.send(result);
        })
        .detach();
    }

    /// Projects realized macOS `CGWindowID`s for the main cockpit and open Settings windows (`RULE-027`).
    fn windows_state_snapshot(&self, cx: &App) -> WindowsStateSnapshot {
        let settings_open = self.is_settings_window_open(cx);
        WindowsStateSnapshot {
            main_window_id: self.main_window_id,
            settings_window_id: if settings_open {
                self.settings_window_id.get()
            } else {
                None
            },
        }
    }

    /// Executes synchronous `ControlCommand::NavigateUi` targets (all targets except async `Settings` window open/close).
    fn execute_sync_navigate_ui(
        &mut self,
        target: UiNavigationTarget,
        cx: &mut Context<Self>,
    ) -> (Result<JsonValue, ControlError>, bool) {
        let target_name = target.target_wire_name();
        let action_name = target.action_wire_name();
        match target {
            UiNavigationTarget::Settings { .. } => (
                Err(ControlError::ExecutionFailed(
                    "settings navigation must run on the async control dispatcher".into(),
                )),
                false,
            ),
            UiNavigationTarget::Kanban { open } => {
                if open {
                    self.open_tickets_kanban_inner(cx);
                    self.kanban_modal = ZoomModalState::Open;
                    self.sync_modal_webview_occlusion();
                } else {
                    self.tickets.cancel_dispatch();
                    self.tickets.dismiss_runbook_popover();
                    self.ticket_detail_modal.close_immediately();
                    self.kanban_modal = ZoomModalState::Closed;
                    self.sync_modal_webview_occlusion();
                    self.reschedule_deadline_timer(cx);
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::TicketDetail { open, ticket_id } => {
                if open {
                    let Some(id) = ticket_id else {
                        return (
                            Err(ControlError::InvalidParams {
                                tool: "navigate_ui".into(),
                                message: "missing required `ticket_id` for ticket_detail open"
                                    .into(),
                            }),
                            false,
                        );
                    };
                    let Some(record) = self
                        .tickets
                        .records
                        .iter()
                        .find(|candidate| candidate.id == id)
                        .cloned()
                    else {
                        return (Err(ControlError::Core(CoreError::UnknownTicket(id))), false);
                    };
                    self.open_ticket_detail_inner(record, cx);
                    self.ticket_detail_modal.zoom = ZoomModalState::Open;
                    self.sync_modal_webview_occlusion();
                } else {
                    self.tickets.dismiss_runbook_popover();
                    self.ticket_detail_modal.close_immediately();
                    self.sync_modal_webview_occlusion();
                    self.reschedule_deadline_timer(cx);
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::CommandPalette { open, query } => {
                if open {
                    self.open_command_palette_inner(query, cx);
                } else {
                    self.close_command_palette_state();
                    self.reschedule_deadline_timer(cx);
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::IconPicker { open, session_id } => {
                if open {
                    let target_id = match resolve_target_session_id(
                        self.runtime.controller(),
                        session_id,
                        "no active session for icon picker",
                    ) {
                        Ok(id) => id,
                        Err(err) => return (Err(err), false),
                    };
                    self.close_full_window_modals_immediately(cx);
                    self.dismiss_transient_overlays();
                    let row_index = self
                        .runtime
                        .controller()
                        .sessions()
                        .iter()
                        .position(|session| session.id == target_id)
                        .unwrap_or(0);
                    let anchor_y_px = 96.0 + (row_index as f32) * 56.0;
                    let initial_pack = active_builtin_icon_for_session(
                        self.runtime.controller(),
                        &self.buddies.controller,
                        target_id,
                    )
                    .map_or_else(|| self.buddies.controller.active_pack(), BuddyIconId::pack);
                    self.buddy_picker = Some(BuddyCharacterPickerState {
                        session_id: target_id,
                        anchor_y_px,
                        selected_pack: initial_pack,
                        custom_tab_selected: false,
                        selected_local_pack_id: None,
                    });
                    self.dismiss_artifact_hover_preview_internal();
                    self.reschedule_deadline_timer_if_sooner(cx);
                } else {
                    self.buddy_picker = None;
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::AmbientPicker { open } => {
                if open {
                    self.close_full_window_modals_immediately(cx);
                    self.dismiss_transient_overlays();
                    if !self.ambient_sliver.is_visible() {
                        if let Err(err) = self.ambient_sliver.set_visible(true) {
                            return (Err(ControlError::Core(err)), false);
                        }
                        self.persist_ambient_state_now();
                    }
                    let _ = self.ambient_sliver.set_picker_open(true);
                    self.reschedule_deadline_timer(cx);
                } else {
                    let _ = self.ambient_sliver.set_picker_open(false);
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::SystemMonitor { open } => {
                if open {
                    self.open_system_monitor_headless(cx);
                } else {
                    self.close_system_monitor_state(cx);
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::SessionTracker { open } => {
                if open {
                    self.open_session_tracker_headless(cx);
                } else if self.close_session_tracker_state() {
                    self.reschedule_deadline_timer(cx);
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::RunbookPopover { open, ticket_id } => {
                if open {
                    let Some(id) = ticket_id else {
                        return (
                            Err(ControlError::InvalidParams {
                                tool: "navigate_ui".into(),
                                message: "missing required `ticket_id` for runbook_popover open"
                                    .into(),
                            }),
                            false,
                        );
                    };
                    let Some(record) = self
                        .tickets
                        .records
                        .iter()
                        .find(|candidate| candidate.id == id)
                        .or_else(|| {
                            self.ticket_detail_modal
                                .resolve_record(&self.tickets.records)
                                .filter(|candidate| candidate.id == id)
                        })
                        .cloned()
                    else {
                        return (Err(ControlError::Core(CoreError::UnknownTicket(id))), false);
                    };
                    self.sidebar_rename = None;
                    self.sidebar_drag = None;
                    self.sidebar_context_menu = None;
                    self.buddy_picker = None;
                    self.ambient_sliver.set_picker_open(false);
                    self.terminal_selection.dismiss_context_menu();
                    self.dismiss_artifact_hover_preview_internal();
                    if !self.tickets.open_runbook_popover(
                        &record,
                        DEFAULT_RUNBOOK_POPOVER_ANCHOR_X_PX,
                        DEFAULT_RUNBOOK_POPOVER_ANCHOR_Y_PX,
                    ) {
                        return (
                            Err(ControlError::InvalidParams {
                                tool: "navigate_ui".into(),
                                message: format!("ticket `{id}` has no runbook step label"),
                            }),
                            false,
                        );
                    }
                } else {
                    self.tickets.dismiss_runbook_popover();
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::SidebarMode(mode) => {
                if !self.set_sidebar_mode(mode, cx) {
                    let message = self
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "failed to update sidebar mode".into());
                    return (Err(ControlError::ExecutionFailed(message)), false);
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::RightTab(tab) => {
                if tab == RightDrawerTab::Transcripts && !self.effective_speak_transcripts_enabled()
                {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "OwO Speak Dictation tile is disabled (re-enable in Settings or set speak_tab_mode = auto)".into(),
                        )),
                        false,
                    );
                }
                if let Err(err) = self.runtime.select_right_drawer_tab(tab) {
                    return (Err(ControlError::Core(err)), false);
                }
                self.active_context_override = None;
                self.last_error = None;
                self.sync_right_drawer_side_effects(cx);
                if tab == RightDrawerTab::Transcripts && self.should_probe_speak_bridge() {
                    self.refresh_speak_transcripts_inner(false, false, cx);
                    self.reschedule_deadline_timer_if_sooner(cx);
                }
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
        }
    }

    /// Immediately closes any open full-window modal overlays (`command_palette`, `session_tracker`, `kanban_modal`, `ticket_detail_modal`, `close_confirm_modal`)
    /// and restores native `WKWebView`/ambient occlusion state (`RULE-027`).
    fn close_full_window_modals_immediately(&mut self, cx: &mut Context<Self>) {
        let had_modal = self.has_open_modal_overlay();
        self.command_palette = None;
        self.session_tracker = None;
        self.close_confirm_modal = None;
        self.clear_system_monitor_state();
        if self.kanban_modal.is_visible() {
            self.tickets.cancel_dispatch();
            self.kanban_modal = ZoomModalState::Closed;
        }
        self.tickets.dismiss_runbook_popover();
        self.ticket_detail_modal.close_immediately();
        self.sync_modal_webview_occlusion();
        if had_modal {
            self.reschedule_deadline_timer(cx);
        }
    }

    /// Returns the loaded declarative `CustomAmbientSpec` for `ambient_id`, if present.
    pub(crate) fn custom_ambient_spec(&self, ambient_id: &str) -> Option<&CustomAmbientSpec> {
        self.assets.ambient(ambient_id)
    }

    /// Returns a live snapshot of cockpit preferences, Hosts, and Session override counts for `SettingsWindow`.
    pub(crate) fn settings_snapshot(&self) -> SettingsSnapshot {
        let controller = self.runtime.controller();
        let session_override_count = controller
            .sessions()
            .iter()
            .filter(|session| self.buddies.controller.has_sprite_override(session.id))
            .count();
        let connection_statuses = self.build_host_connection_statuses();
        let hosts = controller
            .hosts()
            .iter()
            .map(|host| {
                let remote_cfg = self.remote_host_configs.get(&host.id);
                let ssh_alias = match &host.kind {
                    HostKind::Local => None,
                    HostKind::RemoteSsh { alias } => Some(alias.clone()),
                };
                let connection_status = connection_statuses.get(&host.id).cloned().unwrap_or(
                    if matches!(host.kind, HostKind::Local) {
                        HostConnectionStatus::Local
                    } else {
                        HostConnectionStatus::Disconnected
                    },
                );
                SettingsHostRow {
                    id: host.id.clone(),
                    label: host.label.clone(),
                    is_local: matches!(host.kind, HostKind::Local),
                    ssh_alias,
                    tmux_session: remote_cfg.map(|cfg| cfg.tmux_session.clone()),
                    default_working_directory: remote_cfg
                        .and_then(|cfg| cfg.default_working_directory.clone()),
                    connection_status,
                }
            })
            .collect();
        let keep_alive_summary = self
            .keep_alive
            .summary(controller.hosts(), controller.sessions());
        let custom_palettes = self
            .assets
            .palettes()
            .values()
            .map(|p| (p.id.clone(), p.label.clone(), p.colors))
            .collect();
        let custom_ambients = self
            .assets
            .ambients()
            .values()
            .map(|a| (a.id.clone(), a.label.clone()))
            .collect();
        SettingsSnapshot {
            icon_pack: self.buddies.controller.active_pack(),
            active_local_pack_id: self
                .buddies
                .controller
                .active_local_pack_id()
                .map(str::to_string),
            visible_local_packs: self.local_buddy_packs.clone(),
            theme_preset: self.theme_preset,
            custom_palette_id: self.custom_palette_id.clone(),
            custom_palettes,
            attention_color: self.app_settings.attention_color,
            theme_colors: self.theme_colors,
            show_inline_buddies: controller.is_panel_visible(PanelSlot::BuddiesSliver),
            default_sidebar_mode: self.app_settings.default_sidebar_mode,
            terminal_font_size_px: clamp_terminal_font_size_px(
                self.app_settings.terminal.font_size_px,
            ),
            terminal: self.app_settings.terminal.sanitized(),
            ambient_visible: self.ambient_sliver.is_visible(),
            ambient_preset: self.ambient_sliver.preset(),
            custom_ambient_id: self.ambient_sliver.custom_ambient_id().map(str::to_string),
            custom_ambients,
            dangerously_skip_permissions: self.app_settings.dangerously_skip_permissions,
            confirm_close_session: self.app_settings.confirm_close_session,
            keep_alive_enabled: self.keep_alive.is_enabled(),
            keep_alive_headline: keep_alive_summary.headline,
            notifications: self.app_settings.notifications,
            status_bar: self.app_settings.status_bar,
            control_tile_hidden: self.app_settings.control_tile_hidden,
            speak_tab_mode: self.app_settings.speak_tab_mode,
            speak_installed: self.speak_installed,
            speak_transcripts_tab: self.effective_speak_transcripts_enabled(),
            addons: std::array::from_fn(|idx| SettingsAddonSnapshot {
                installed: self.addons_state.installed_flags[idx],
                busy: self.addons_state.busy[idx],
                last_error: self.addons_state.last_error[idx].clone(),
                learn_more_expanded: self.addons_state.learn_more_expanded[idx],
            }),
            session_override_count,
            hosts,
        }
    }

    /// Returns the active terminal row line height in logical pixels derived from `font_size_px` and `line_height_percent`.
    fn active_terminal_line_height_px(&self) -> f32 {
        self.app_settings.terminal.effective_line_height_px()
    }

    /// Builds the live per-frame `TerminalRenderConfig` reflecting `app_settings.terminal` and blink phase.
    fn active_terminal_render_config(&self) -> TerminalRenderConfig {
        TerminalRenderConfig::from_terminal_settings(
            &self.app_settings.terminal,
            self.cursor_blink_visible,
        )
    }

    /// Pushes the resolved `TerminalVtConfig` and `macos_option_as_alt` live into every active terminal backend.
    fn sync_terminal_vt_config(&mut self) {
        let vt_config = self.app_settings.terminal.to_vt_config(&self.theme_colors);
        self.runtime.apply_terminal_config(vt_config);
        self.runtime
            .set_option_as_alt(self.app_settings.terminal.macos_option_as_alt);
    }

    /// Finalizes any `app_settings.terminal` mutation with live VT sync, cache invalidation, PTY resize, timer sync, and persistence.
    fn finish_terminal_settings_change(
        &mut self,
        before: &TerminalSettings,
        cx: &mut Context<Self>,
    ) {
        let after = &self.app_settings.terminal;
        let layout_changed = before.font_family != after.font_family
            || before.font_size_px != after.font_size_px
            || before.line_height_percent != after.line_height_percent
            || before.padding_x_px != after.padding_x_px
            || before.padding_y_px != after.padding_y_px;
        let font_metrics_changed =
            before.font_family != after.font_family || before.font_size_px != after.font_size_px;

        self.sync_terminal_vt_config();
        *self.shaped_row_cache.borrow_mut() = ShapedRowCache::new();
        self.cached_snapshot = None;
        self.snapshot_dirty = true;

        if font_metrics_changed {
            self.cached_cell_width = None;
        }
        if layout_changed {
            self.terminal_selection.clear();
            self.terminal_selection.dismiss_context_menu();
            self.scroll_pixel_remainder = 0.0;
            if let Some(bounds) = self.terminal_selection.canvas_bounds()
                && let Some((_, _, _, cached_width)) = self.cached_cell_width
            {
                let _ = self.resize_and_snapshot(bounds, f32::from(cached_width), cx);
            }
        }
        if !self.app_settings.terminal.mouse_hide_while_typing {
            self.mouse_hidden_while_typing = false;
        }
        let now_ms = self.elapsed_ms();
        self.reset_cursor_blink_solid(now_ms);
        self.reschedule_deadline_timer(cx);
        self.persist_settings_now();
        cx.notify();
    }

    /// Applies a partial `TerminalSettingsUpdate` live across VT backends, renderer caches, input handlers, and `settings.json`.
    pub(crate) fn apply_terminal_settings_update(
        &mut self,
        update: TerminalSettingsUpdate,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some(ref raw_family) = update.font_family {
            let _ = validate_font_family(raw_family).map_err(|err| err.to_string())?;
        }
        let before = self.app_settings.terminal.clone();
        self.app_settings.terminal.apply_update(&update);
        self.app_settings.terminal = self.app_settings.terminal.sanitized();
        self.app_settings.terminal_font_size_px = self.app_settings.terminal.font_size_px;
        self.finish_terminal_settings_change(&before, cx);
        Ok(())
    }

    /// Resets every terminal typography, color, cursor, padding, scrollback, and input preference back to defaults live.
    #[allow(dead_code)]
    pub(crate) fn reset_terminal_settings(&mut self, cx: &mut Context<Self>) {
        let before = self.app_settings.terminal.clone();
        self.app_settings.terminal = TerminalSettings::default();
        self.app_settings.terminal_font_size_px = self.app_settings.terminal.font_size_px;
        self.finish_terminal_settings_change(&before, cx);
    }

    /// Applies a pre-parsed Ghostty `TerminalSettingsUpdate` live across the cockpit.
    #[allow(dead_code)]
    pub(crate) fn import_ghostty_config_from_update(
        &mut self,
        update: TerminalSettingsUpdate,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.apply_terminal_settings_update(update, cx)
    }

    /// Loads a Ghostty configuration file from `path` (or the first existing standard macOS path) and applies it live.
    #[allow(dead_code)]
    pub(crate) fn import_ghostty_config(
        &mut self,
        path: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> Result<GhosttyImportReport, String> {
        let resolved_path = match path {
            Some(explicit) => explicit.to_path_buf(),
            None => {
                let home = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .ok_or_else(|| "HOME is not set; pass an explicit Ghostty config path".to_string())?;
                default_ghostty_config_paths(&home)
                    .into_iter()
                    .find(|candidate| candidate.exists())
                    .ok_or_else(|| {
                        "no Ghostty config found in ~/.config/ghostty/config or ~/Library/Application Support/com.mitchellh.ghostty/config".to_string()
                    })?
            }
        };
        let (update, report) =
            load_ghostty_config_file(&resolved_path).map_err(|err| err.to_string())?;
        self.apply_terminal_settings_update(update, cx)?;
        Ok(report)
    }

    /// Sets the terminal monospace font size (clamped `9..=28 px`), mirrors `app_settings.terminal.font_size_px`,
    /// clears shaped-row caches, immediately resizes PTY/tmux viewports when window geometry is available,
    /// persists `settings.json`, and notifies observers including `SettingsWindow`.
    pub(crate) fn set_terminal_font_size_px(
        &mut self,
        next_px: u8,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let clamped = clamp_terminal_font_size_px(next_px);
        let current = clamp_terminal_font_size_px(self.app_settings.terminal.font_size_px);
        if clamped == current
            && self.app_settings.terminal_font_size_px == clamped
            && self.app_settings.terminal.font_size_px == clamped
        {
            return;
        }
        self.app_settings.terminal_font_size_px = clamped;
        self.app_settings.terminal.font_size_px = clamped;
        self.cached_cell_width = None;
        *self.shaped_row_cache.borrow_mut() = ShapedRowCache::new();
        self.terminal_selection.clear();
        self.terminal_selection.dismiss_context_menu();
        self.scroll_pixel_remainder = 0.0;
        self.cached_snapshot = None;
        self.snapshot_dirty = true;

        if let Some(window) = window
            && let Some(bounds) = self.terminal_selection.canvas_bounds()
        {
            let cell_width = self.cached_or_measure_cell_width(window);
            let _ = self.resize_and_snapshot(bounds, f32::from(cell_width), cx);
        }

        self.persist_settings_now();
        cx.notify();
    }

    /// Increases terminal font size by one step (`Cmd+` / `Cmd=`), clamped to `28 px`.
    pub(crate) fn zoom_in_terminal_font(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let next = clamp_terminal_font_size_px(
            clamp_terminal_font_size_px(self.app_settings.terminal_font_size_px)
                .saturating_add(TERMINAL_FONT_SIZE_STEP_PX),
        );
        self.set_terminal_font_size_px(next, window, cx);
    }

    /// Decreases terminal font size by one step (`Cmd-`), clamped to `9 px`.
    pub(crate) fn zoom_out_terminal_font(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let next = clamp_terminal_font_size_px(
            clamp_terminal_font_size_px(self.app_settings.terminal_font_size_px)
                .saturating_sub(TERMINAL_FONT_SIZE_STEP_PX),
        );
        self.set_terminal_font_size_px(next, window, cx);
    }

    /// Resets terminal font size to `DEFAULT_TERMINAL_FONT_SIZE_PX` (`13 px`, `Cmd+0`).
    pub(crate) fn reset_terminal_font_size(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.set_terminal_font_size_px(DEFAULT_TERMINAL_FONT_SIZE_PX, window, cx);
    }

    /// Performs a global `Cmd+R` full live refresh: clears terminal caches/selection, immediately reconciles
    /// all live Sessions' status/subagents/context/cwd/liveness, forces an active-terminal hard redraw
    /// (`SIGWINCH` bounce + tmux resync with redraw suppression), bypasses `agy` usage cooldown to probe fresh
    /// plan usage, `agy` `transcript.jsonl` context %, and System Monitor metrics, and syncs Tickets.
    pub(crate) fn refresh_all_and_redraw_terminal(&mut self, cx: &mut Context<Self>) {
        *self.shaped_row_cache.borrow_mut() = ShapedRowCache::new();
        self.terminal_selection.clear();
        self.terminal_selection.dismiss_context_menu();
        self.cached_snapshot = None;
        self.snapshot_dirty = true;
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        let mut tracking_changed = false;
        match self.runtime.force_refresh_all_session_tracking() {
            Ok(changed) => tracking_changed = changed,
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        if let Err(err) = self.runtime.hard_redraw_active_session() {
            self.last_error = Some(err.to_string());
        }
        self.pty_wakeup_signal.signal();
        if self.sim_mode {
            #[cfg(any(test, feature = "sim-harness"))]
            if let Some(monitor) = self.system_monitor.as_mut() {
                let selected_host_id = monitor.selected_host_id().clone();
                if let Some(snapshot) = self.sim_system_metrics.get(&selected_host_id).cloned() {
                    monitor.apply_snapshot(snapshot);
                }
            }
        } else {
            invalidate_all_agy_usage_caches();
            self.trigger_full_refresh_background_probes(cx);
            self.reconcile_active_session_artifacts(true, cx);
            self.refresh_local_addon_statuses(cx);
            if self.should_probe_speak_bridge() {
                self.refresh_speak_transcripts_inner(true, true, cx);
            }
        }
        self.refresh_tickets(cx);
        if tracking_changed {
            self.notify_panels(
                route_panel_dirty_mask(FrameDirtyInputs {
                    chrome_dirty: true,
                    status_bar_changed: true,
                    system_monitor_visible: self.system_monitor.is_some(),
                    ..Default::default()
                }),
                cx,
            );
        }
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();
    }

    /// Triggers a full `Cmd+R` mass refresh from Settings and emits a confirmation toast.
    pub(crate) fn refresh_all_with_toast(&mut self, cx: &mut Context<Self>) {
        self.refresh_all_and_redraw_terminal(cx);
        self.push_toast(
            ToastRequest::new(
                ToastKind::Success,
                "Refreshed all sessions, stats, tickets, and context",
            ),
            cx,
        );
        cx.notify();
    }

    /// Returns `(session_id, cwd)` for `session_id` when it is running `agy` (`GeminiAntigravity`) with a non-empty working directory.
    fn agy_context_target_for_session(&self, session_id: SessionId) -> Option<(SessionId, String)> {
        let session = self.runtime.controller().session(session_id)?;
        if session.detected_agent != DetectedAgentKind::GeminiAntigravity {
            return None;
        }
        let cwd = session
            .working_directory
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())?;
        Some((session.id, cwd.to_string()))
    }

    /// Applies a polled `agy` `transcript.jsonl` context reading to `session_id` if it still matches `(GeminiAntigravity, cwd)`.
    ///
    /// Returns `(status_bar_context_changed, sidebar_telemetry_changed)`.
    fn apply_polled_agy_context(
        &mut self,
        session_id: SessionId,
        polled_cwd: &str,
        next_agy_context: Option<AgySessionContext>,
    ) -> (bool, bool) {
        let still_matching = self
            .runtime
            .controller()
            .session(session_id)
            .is_some_and(|session| {
                session.detected_agent == DetectedAgentKind::GeminiAntigravity
                    && session.working_directory.as_deref().map(str::trim) == Some(polled_cwd)
            });
        if !still_matching {
            return (false, false);
        }
        let mut context_changed = false;
        let prev_ctx = self.status_bar_agy_context_by_session.get(&session_id);
        if prev_ctx != next_agy_context.as_ref() {
            context_changed = true;
            match &next_agy_context {
                Some(ctx) => {
                    self.status_bar_agy_context_by_session
                        .insert(session_id, ctx.clone());
                }
                None => {
                    self.status_bar_agy_context_by_session.remove(&session_id);
                }
            }
        }
        let fallback_pct = next_agy_context
            .as_ref()
            .map(|ctx| ctx.context_used_percent);
        let now_ms = self.elapsed_ms();
        let telemetry_changed = match self.runtime.set_session_fallback_context_percent(
            session_id,
            fallback_pct,
            now_ms,
        ) {
            Ok(changed) => changed,
            Err(err) => {
                eprintln!(
                    "owo-mux failed to apply agy fallback context for {session_id}: {err}"
                );
                false
            }
        };
        (context_changed, telemetry_changed)
    }

    /// Spawns an immediate one-shot `Utility`-QoS full refresh of active Host system metrics (CPU/RAM/Disk),
    /// agent plan usage (`5h`/`7d`/`pace`), and `agy` `transcript.jsonl` context % for active and local unfocused `agy` Sessions.
    fn trigger_full_refresh_background_probes(&mut self, cx: &mut Context<Self>) {
        self.manual_refresh_generation = self.manual_refresh_generation.wrapping_add(1);
        let generation = self.manual_refresh_generation;

        let active_host_id = self.active_status_bar_host_id();
        if self
            .system_monitor
            .as_ref()
            .is_some_and(|monitor| monitor.selected_host_id() != &active_host_id)
        {
            self.restart_system_monitor_poll_task(cx);
        }

        let Some(target) = self.build_metrics_host_target(&active_host_id) else {
            self.manual_refresh_task = None;
            return;
        };

        let prev_cpu_ticks = self
            .system_monitor
            .as_ref()
            .and_then(|monitor| monitor.last_cpu_ticks(&active_host_id))
            .or_else(|| {
                self.last_system_metrics_by_host
                    .get(&active_host_id)
                    .and_then(|snap| snap.raw_cpu_ticks.clone())
            });

        let active_session_id = self.runtime.controller().active_session_id();
        let active_agy_target =
            active_session_id.and_then(|id| self.agy_context_target_for_session(id));
        let local_host_id = self.runtime.local_host_id().clone();
        let extra_local_agy_targets: Vec<(SessionId, String)> = self
            .runtime
            .controller()
            .sessions()
            .iter()
            .filter(|session| {
                Some(session.id) != active_session_id
                    && session.host_id == local_host_id
                    && session.detected_agent == DetectedAgentKind::GeminiAntigravity
            })
            .filter_map(|session| {
                let cwd = session
                    .working_directory
                    .as_deref()
                    .map(str::trim)
                    .filter(|dir| !dir.is_empty())?;
                Some((session.id, cwd.to_string()))
            })
            .collect();

        let usage_override = self.bridges_config.usage_tsv_path.clone();
        let collect_usage = self.bridges_config.usage_pill_enabled;

        self.manual_refresh_task = Some(cx.spawn(async move |this, cx| {
            let agy_cwd = active_agy_target.as_ref().map(|(_, cwd)| cwd.clone());
            let result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                let (snapshot, active_agy_context) = collect_status_bar_metrics_for_host(
                    &target,
                    prev_cpu_ticks.as_ref(),
                    collect_usage,
                    agy_cwd.as_deref(),
                    usage_override.as_deref(),
                )?;
                let extra_contexts: Vec<(SessionId, String, Option<AgySessionContext>)> =
                    extra_local_agy_targets
                        .into_iter()
                        .map(|(session_id, cwd)| {
                            let ctx = read_local_agy_session_context(Some(cwd.as_str()));
                            (session_id, cwd, ctx)
                        })
                        .collect();
                Ok::<_, CoreError>((snapshot, active_agy_context, extra_contexts))
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                if shell.manual_refresh_generation != generation {
                    return;
                }
                shell.manual_refresh_task = None;
                let host_still_registered = shell
                    .runtime
                    .controller()
                    .hosts()
                    .iter()
                    .any(|host| host.id == active_host_id);
                if !host_still_registered {
                    return;
                }
                let poll_now = Instant::now();
                shell
                    .status_bar_agy_context_by_session
                    .retain(|session_id, _| {
                        shell.runtime.controller().session(*session_id).is_some()
                    });
                match result {
                    Ok((snapshot, active_agy_context, extra_contexts)) => {
                        let metrics_changed = Self::status_bar_system_metrics_changed(
                            shell.last_system_metrics_by_host.get(&active_host_id),
                            &snapshot,
                        );
                        shell
                            .last_system_metrics_by_host
                            .insert(active_host_id.clone(), snapshot.clone());
                        let mut modal_updated = false;
                        if let Some(monitor) = shell.system_monitor.as_mut()
                            && monitor.selected_host_id() == &active_host_id
                        {
                            monitor.apply_snapshot(snapshot.clone());
                            modal_updated = true;
                        }
                        let usage_changed = if shell.bridges_config.usage_pill_enabled {
                            CachedHostUsage::record_success(
                                &mut shell.status_bar_usage_by_host,
                                active_host_id.clone(),
                                snapshot.agent_usage,
                                snapshot.collected_at_epoch_secs,
                                poll_now,
                            )
                        } else {
                            false
                        };
                        let mut context_changed = false;
                        let mut telemetry_changed = false;
                        if let Some((session_id, polled_cwd)) = active_agy_target {
                            let (ctx_changed, tel_changed) = shell.apply_polled_agy_context(
                                session_id,
                                &polled_cwd,
                                active_agy_context,
                            );
                            context_changed |= ctx_changed;
                            telemetry_changed |= tel_changed;
                        }
                        for (session_id, polled_cwd, next_ctx) in extra_contexts {
                            let (ctx_changed, tel_changed) =
                                shell.apply_polled_agy_context(session_id, &polled_cwd, next_ctx);
                            context_changed |= ctx_changed;
                            telemetry_changed |= tel_changed;
                        }
                        shell.sync_status_bar_usage_poll_task(cx);
                        if metrics_changed
                            || usage_changed
                            || context_changed
                            || telemetry_changed
                            || modal_updated
                        {
                            shell.notify_panels(
                                route_panel_dirty_mask(FrameDirtyInputs {
                                    chrome_dirty: telemetry_changed,
                                    status_bar_changed: metrics_changed
                                        || usage_changed
                                        || context_changed
                                        || telemetry_changed,
                                    system_monitor_visible: modal_updated,
                                    ..Default::default()
                                }),
                                cx,
                            );
                            if modal_updated {
                                cx.notify();
                            }
                        }
                    }
                    Err(err) => {
                        let changed = if shell.bridges_config.usage_pill_enabled {
                            let (usage_changed, log_error) = CachedHostUsage::record_failure(
                                &mut shell.status_bar_usage_by_host,
                                active_host_id.clone(),
                                err.to_string(),
                                current_epoch_secs(),
                                poll_now,
                            );
                            if let Some(message) = log_error {
                                eprintln!(
                                    "owo-mux full refresh probe failed for `{active_host_id}`: {message}"
                                );
                            }
                            usage_changed
                        } else {
                            eprintln!(
                                "owo-mux full refresh probe failed for `{active_host_id}`: {err}"
                            );
                            false
                        };
                        let mut modal_updated = false;
                        if let Some(monitor) = shell.system_monitor.as_mut()
                            && monitor.selected_host_id() == &active_host_id
                        {
                            monitor.apply_error(active_host_id.clone(), err.to_string());
                            modal_updated = true;
                        }
                        if changed || modal_updated {
                            shell.notify_panels(
                                route_panel_dirty_mask(FrameDirtyInputs {
                                    status_bar_changed: changed,
                                    system_monitor_visible: modal_updated,
                                    ..Default::default()
                                }),
                                cx,
                            );
                            if modal_updated {
                                cx.notify();
                            }
                        }
                    }
                }
            });
        }));
    }

    /// Clears every per-Session Buddy sprite override across all live Sessions while preserving custom notes.
    pub(crate) fn reset_all_buddy_overrides(&mut self, cx: &mut Context<Self>) {
        self.buddies.controller.clear_all_sprite_overrides();
        self.persist_sessions_now();
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();
    }

    /// Unified live theme mutation shared by Settings, Command Palette, and `ControlCommand::SetTheme` (`RULE-027`).
    ///
    /// Updates `theme_preset`, `theme_colors` (applying `attention_color` and optional MCP token `overrides`),
    /// and `app_settings`, resets `shaped_row_cache`, persists `settings.json`, and notifies observers
    /// (including any open `SettingsWindow`). Returns `true` when any theme state changed.
    fn apply_theme_update(
        &mut self,
        next_preset: Option<ThemePreset>,
        next_attention_color: Option<Option<u32>>,
        overrides: Option<&ThemeOverrides>,
        cx: &mut Context<Self>,
    ) -> bool {
        if next_preset.is_none()
            && let Some(custom_id) = self.custom_palette_id.clone()
            && let Some(palette) = self.assets.palette(&custom_id)
        {
            let target_attention =
                next_attention_color.unwrap_or(self.app_settings.attention_color);
            let mut next_colors = palette.colors.with_attention_color(target_attention);
            if let Some(ov) = overrides {
                next_colors = next_colors.with_overrides(ov);
            }
            let attention_changed = target_attention != self.app_settings.attention_color;
            if !attention_changed && next_colors == self.theme_colors {
                return false;
            }
            self.app_settings.attention_color = target_attention;
            self.theme_colors = next_colors;
            self.sync_terminal_vt_config();
            self.cached_snapshot = None;
            self.snapshot_dirty = true;
            *self.shaped_row_cache.borrow_mut() = ShapedRowCache::new();
            if attention_changed {
                self.persist_settings_now();
            }
            cx.notify();
            return true;
        }
        let had_custom = self.custom_palette_id.is_some();
        if next_preset.is_some() {
            self.custom_palette_id = None;
        }
        let Some(transition) = resolve_next_theme_state(
            self.theme_preset,
            self.app_settings.attention_color,
            self.theme_colors,
            next_preset,
            next_attention_color,
            overrides,
        ) else {
            if had_custom && next_preset.is_some() {
                let mut next_colors =
                    ThemeColors::resolve(self.theme_preset, self.app_settings.attention_color);
                if let Some(ov) = overrides {
                    next_colors = next_colors.with_overrides(ov);
                }
                self.theme_colors = next_colors;
                self.sync_terminal_vt_config();
                self.cached_snapshot = None;
                self.snapshot_dirty = true;
                *self.shaped_row_cache.borrow_mut() = ShapedRowCache::new();
                self.persist_asset_selections_now();
                cx.notify();
                return true;
            }
            return false;
        };
        self.theme_preset = transition.preset;
        self.theme_colors = transition.colors;
        self.app_settings.theme_preset = transition.preset;
        self.app_settings.attention_color = transition.attention_color;
        self.sync_terminal_vt_config();
        self.cached_snapshot = None;
        self.snapshot_dirty = true;
        *self.shaped_row_cache.borrow_mut() = ShapedRowCache::new();
        if transition.settings_changed {
            self.persist_settings_now();
        }
        if had_custom && next_preset.is_some() {
            self.persist_asset_selections_now();
        }
        cx.notify();
        true
    }

    /// Activates a saved custom color palette live across windows and persists `assets/selections.json`.
    pub(crate) fn set_custom_palette(&mut self, palette_id: &str, cx: &mut Context<Self>) {
        let Some(palette) = self.assets.palette(palette_id) else {
            return;
        };
        let next_colors = palette
            .colors
            .with_attention_color(self.app_settings.attention_color);
        if self.custom_palette_id.as_deref() == Some(palette_id) && self.theme_colors == next_colors
        {
            return;
        }
        self.custom_palette_id = Some(palette_id.to_string());
        self.theme_colors = next_colors;
        self.sync_terminal_vt_config();
        self.cached_snapshot = None;
        self.snapshot_dirty = true;
        *self.shaped_row_cache.borrow_mut() = ShapedRowCache::new();
        self.persist_asset_selections_now();
        cx.notify();
    }

    /// Atomically persists active custom palette, workspace Buddy, and local pack selections to `assets/selections.json`.
    fn persist_asset_selections_now(&self) {
        let selections = ActiveAssetSelections {
            palette_id: self.custom_palette_id.clone(),
            workspace_buddy_id: self
                .buddies
                .controller
                .active_custom_buddy_id()
                .map(str::to_string),
            workspace_pack_id: self
                .buddies
                .controller
                .active_local_pack_id()
                .map(str::to_string),
        };
        if let Err(err) = self.assets.save_selections(&selections) {
            eprintln!("owo-mux failed to persist asset selections: {err}");
        }
    }

    /// Switches the cockpit Theme Preset live across both windows and persists `settings.json` atomically.
    pub(crate) fn set_theme_preset(&mut self, preset: ThemePreset, cx: &mut Context<Self>) {
        self.apply_theme_update(Some(preset), None, None, cx);
    }

    /// Sets or clears the custom Needs-Attention highlight color live across both windows and persists `settings.json`.
    pub(crate) fn set_attention_color(
        &mut self,
        attention_color: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        self.apply_theme_update(None, Some(attention_color), None, cx);
    }

    /// Toggles inline Sidebar Buddy sprites live from current cockpit visibility and persists `settings.json`.
    pub(crate) fn toggle_show_inline_buddies(&mut self, cx: &mut Context<Self>) {
        let next_visible = !self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::BuddiesSliver);
        self.set_show_inline_buddies(next_visible, cx);
    }

    /// Sets inline Sidebar Buddy sprite visibility live and persists the preference to `settings.json`.
    pub(crate) fn set_show_inline_buddies(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::BuddiesSliver)
            == visible
            && self.app_settings.show_inline_buddies == visible
        {
            return;
        }
        match self
            .runtime
            .set_panel_visible(PanelSlot::BuddiesSliver, visible)
        {
            Ok(_) => {
                self.last_error = None;
                self.app_settings.show_inline_buddies = visible;
                if !visible {
                    self.buddy_picker = None;
                }
                self.persist_settings_now();
                self.reschedule_deadline_timer(cx);
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// Updates the default Sidebar mode preference, applies its mode live, and persists `settings.json`.
    pub(crate) fn set_default_sidebar_mode(
        &mut self,
        mode: DefaultSidebarMode,
        cx: &mut Context<Self>,
    ) {
        let target_sidebar_mode = mode.to_sidebar_mode();
        if self.app_settings.default_sidebar_mode == mode
            && self.sidebar_mode == target_sidebar_mode
        {
            return;
        }
        if self.set_sidebar_mode(target_sidebar_mode, cx) {
            self.app_settings.default_sidebar_mode = mode;
            self.terminal_selection.dismiss_context_menu();
            self.persist_settings_now();
        }
        cx.notify();
    }

    /// Toggles the global `dangerously_skip_permissions` setting and persists `settings.json` atomically.
    pub(crate) fn toggle_dangerously_skip_permissions(&mut self, cx: &mut Context<Self>) {
        let next = !self.app_settings.dangerously_skip_permissions;
        self.set_dangerously_skip_permissions(next, cx);
    }

    /// Sets the global `dangerously_skip_permissions` preference and persists `settings.json` atomically.
    pub(crate) fn set_dangerously_skip_permissions(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if self.app_settings.dangerously_skip_permissions == enabled {
            return;
        }
        self.app_settings.dangerously_skip_permissions = enabled;
        self.persist_settings_now();
        cx.notify();
    }

    /// Toggles the `confirm_close_session` setting and persists `settings.json` atomically.
    pub(crate) fn toggle_confirm_close_session(&mut self, cx: &mut Context<Self>) {
        let next = !self.app_settings.confirm_close_session;
        self.set_confirm_close_session(next, cx);
    }

    /// Sets the `confirm_close_session` preference and persists `settings.json` atomically.
    pub(crate) fn set_confirm_close_session(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.app_settings.confirm_close_session == enabled {
            return;
        }
        self.app_settings.confirm_close_session = enabled;
        self.persist_settings_now();
        cx.notify();
    }

    /// Toggles the persisted Keep Alive ("caffeine") preference and acquires or releases the macOS assertion cleanly (`RULE-025`).
    pub(crate) fn toggle_keep_alive_setting(&mut self, cx: &mut Context<Self>) {
        let next = !self.keep_alive.is_enabled();
        if let Err(err) = self.set_keep_alive_enabled(next, cx) {
            eprintln!("owo-mux failed to toggle Keep Alive assertion: {err}");
        }
    }

    /// Acquires or releases `KeepAliveController`'s macOS assertion, persists `keep_alive_enabled`, and refreshes power telemetry (`RULE-025`, `PROG-064`).
    pub(crate) fn set_keep_alive_enabled(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        let transition = if enabled {
            self.keep_alive.enable()
        } else {
            self.keep_alive.disable()
        };
        match transition {
            Ok(state) => {
                self.app_settings.keep_alive_enabled = state.enabled;
                self.keep_alive_error = None;
                self.last_error = None;
                if state.enabled {
                    if self.keep_alive_enabled_since.is_none() {
                        self.keep_alive_enabled_since = Some(Instant::now());
                    }
                    self.sync_keep_alive_power_observer();
                    self.trigger_keep_alive_environment_probe(cx);
                    self.reschedule_deadline_timer_if_sooner(cx);
                } else {
                    self.keep_alive_enabled_since = None;
                    self.sync_keep_alive_power_observer();
                    self.reschedule_deadline_timer(cx);
                }
                self.persist_settings_now();
                cx.notify();
                Ok(())
            }
            Err(err) => {
                self.keep_alive_error = Some(err.to_string());
                self.last_error = Some(err.to_string());
                cx.notify();
                Err(err)
            }
        }
    }

    /// Applies a partial `StatusBarSettingsUpdate` (shared by `SettingsWindow` toggles and MCP/CLI `update_settings`), persists `settings.json`, and syncs the 0 Hz / 10 s background usage poller (`RULE-027`).
    pub(crate) fn apply_status_bar_settings_update(
        &mut self,
        update: StatusBarSettingsUpdate,
        cx: &mut Context<Self>,
    ) {
        let before = self.app_settings.status_bar;
        update.apply_to(&mut self.app_settings.status_bar);
        if self.app_settings.status_bar == before {
            return;
        }
        self.persist_settings_now();
        self.sync_status_bar_usage_poll_task(cx);
        cx.notify();
    }

    /// Returns `true` when the Bottom Status Bar should refresh CPU/RAM/Disk stats for the active Host (0 Hz when hidden or inactive).
    fn status_bar_needs_system_metrics_polling(&self) -> bool {
        self.window_is_active
            && self.app_settings.status_bar.visible
            && self.app_settings.status_bar.show_system_summary
    }

    /// Returns `true` when the Bottom Status Bar should refresh plan usage cache rows for `target_host_id`.
    fn status_bar_needs_plan_usage_polling(&self, target_host_id: &HostId) -> bool {
        if !self.bridges_config.usage_pill_enabled
            || !self.app_settings.status_bar.needs_usage_cache()
        {
            return false;
        }
        if target_host_id == self.runtime.local_host_id() {
            return local_usage_cache_file_present(self.bridges_config.usage_tsv_path.as_deref());
        }
        true
    }

    /// Returns `true` while the `⌘S` System Monitor modal is actively polling `host_id` at 1 Hz.
    fn is_system_monitor_polling_host(&self, host_id: &HostId) -> bool {
        self.system_monitor_poll_task.is_some()
            && self
                .system_monitor
                .as_ref()
                .is_some_and(|monitor| monitor.selected_host_id() == host_id)
    }

    /// Returns `true` when `next` changes the rounded CPU %, RAM %, or primary Disk % rendered in the Bottom Status Bar.
    fn status_bar_system_metrics_changed(
        previous: Option<&owo_mux_core::SystemMetricsSnapshot>,
        next: &owo_mux_core::SystemMetricsSnapshot,
    ) -> bool {
        let summary = |snap: &owo_mux_core::SystemMetricsSnapshot| {
            let cpu = snap
                .cpu
                .global_percent
                .is_finite()
                .then(|| owo_mux_core::normalize_plan_percent(snap.cpu.global_percent));
            let ram = (snap.memory.ram_total_bytes > 0)
                .then(|| owo_mux_core::normalize_plan_percent(snap.memory.ram_percent()));
            let disk = snap
                .storage
                .iter()
                .find(|vol| vol.mount_point == "/" && vol.total_bytes > 0)
                .or_else(|| snap.storage.iter().find(|vol| vol.total_bytes > 0))
                .map(|vol| owo_mux_core::normalize_plan_percent(vol.used_percent()));
            (cpu, ram, disk)
        };
        previous.map(summary) != Some(summary(next))
    }

    /// Returns `true` strictly when the Bottom Status Bar should run its 10 s background usage/system-stats refresher (0 Hz otherwise).
    fn status_bar_needs_usage_polling(&self) -> bool {
        if !self.window_is_active || !self.app_settings.status_bar.visible {
            return false;
        }
        if self.app_settings.status_bar.show_system_summary
            || self.active_agy_context_session().is_some()
        {
            return true;
        }
        let target_host_id = self.active_status_bar_host_id();
        self.status_bar_needs_plan_usage_polling(&target_host_id)
    }

    /// Returns the Host ID of the currently active Session, falling back to the local Host when no Session is active.
    fn active_status_bar_host_id(&self) -> HostId {
        let controller = self.runtime.controller();
        controller
            .active_session_id()
            .and_then(|id| controller.session(id))
            .map(|session| session.host_id.clone())
            .unwrap_or_else(|| self.runtime.local_host_id().clone())
    }

    /// Returns `(session_id, cwd)` for the active Session when it is running `agy` (`GeminiAntigravity`)
    /// with a known working directory, eligible for direct `transcript.jsonl` context reads.
    fn active_agy_context_session(&self) -> Option<(SessionId, String)> {
        if !self.app_settings.status_bar.show_context_window {
            return None;
        }
        let controller = self.runtime.controller();
        let session = controller
            .active_session_id()
            .and_then(|id| controller.session(id))?;
        if session.detected_agent != DetectedAgentKind::GeminiAntigravity {
            return None;
        }
        let cwd = session
            .working_directory
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())?;
        Some((session.id, cwd.to_string()))
    }

    /// Starts, retargets, or stops the 10 s Utility-QoS background usage cache poller, guaranteeing 0 Hz when hidden or inactive.
    fn sync_status_bar_usage_poll_task(&mut self, cx: &mut Context<Self>) {
        if self.sim_mode {
            self.status_bar_usage_poll_task = None;
            self.status_bar_usage_poll_host_id = None;
            return;
        }
        if !self.status_bar_needs_usage_polling() {
            self.status_bar_usage_poll_task = None;
            self.status_bar_usage_poll_host_id = None;
            self.status_bar_usage_poll_generation =
                self.status_bar_usage_poll_generation.wrapping_add(1);
            return;
        }
        let target_host_id = self.active_status_bar_host_id();
        let needs_initial_metrics = self.app_settings.status_bar.show_system_summary
            && !self.last_system_metrics_by_host.contains_key(&target_host_id);
        if self.status_bar_usage_poll_task.is_some()
            && self.status_bar_usage_poll_host_id.as_ref() == Some(&target_host_id)
            && !needs_initial_metrics
        {
            return;
        }
        let Some(target) = self.build_metrics_host_target(&target_host_id) else {
            self.status_bar_usage_poll_task = None;
            self.status_bar_usage_poll_host_id = None;
            self.status_bar_usage_poll_generation =
                self.status_bar_usage_poll_generation.wrapping_add(1);
            return;
        };

        self.status_bar_usage_poll_generation =
            self.status_bar_usage_poll_generation.wrapping_add(1);
        let generation = self.status_bar_usage_poll_generation;
        self.status_bar_usage_poll_host_id = Some(target_host_id.clone());

        let interval = Duration::from_millis(STATUS_BAR_USAGE_REFRESH_INTERVAL_MS);
        let now = Instant::now();
        let initial_delay = if needs_initial_metrics {
            None
        } else {
            self.status_bar_usage_by_host
                .get(&target_host_id)
                .and_then(|cached| cached.remaining_throttle_delay(interval, now))
        };

        let usage_override = self.bridges_config.usage_tsv_path.clone();
        self.status_bar_usage_poll_task = Some(cx.spawn(async move |this, cx| {
            if let Some(delay) = initial_delay
                && !delay.is_zero()
            {
                cx.background_executor().timer(delay).await;
            }
            loop {
                let target_for_poll = target.clone();
                let Ok((active_agy_target, need_metrics, need_usage, prev_cpu_ticks)) =
                    this.read_with(cx, |shell, _| {
                        let agy_target = shell.active_agy_context_session();
                        let want_metrics = shell.status_bar_needs_system_metrics_polling()
                            && !shell.is_system_monitor_polling_host(&target_host_id);
                        let want_usage = agy_target.is_some()
                            || shell.status_bar_needs_plan_usage_polling(&target_host_id);
                        let prev_ticks = shell
                            .last_system_metrics_by_host
                            .get(&target_host_id)
                            .and_then(|snap| snap.raw_cpu_ticks.clone());
                        (agy_target, want_metrics, want_usage, prev_ticks)
                    })
                else {
                    break;
                };
                let agy_cwd_for_poll = active_agy_target.as_ref().map(|(_, cwd)| cwd.clone());
                let override_for_poll = usage_override.clone();
                struct StatusBarPollOutcome {
                    snapshot: Option<owo_mux_core::SystemMetricsSnapshot>,
                    usage: Option<(UsageCacheState, i64)>,
                    agy_context: Option<AgySessionContext>,
                }
                let result: Result<StatusBarPollOutcome, CoreError> = if need_metrics {
                    spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                        let (snapshot, agy_context) = collect_status_bar_metrics_for_host(
                            &target_for_poll,
                            prev_cpu_ticks.as_ref(),
                            need_usage,
                            agy_cwd_for_poll.as_deref(),
                            override_for_poll.as_deref(),
                        )?;
                        let usage = need_usage
                            .then(|| (snapshot.agent_usage.clone(), snapshot.collected_at_epoch_secs));
                        Ok(StatusBarPollOutcome {
                            snapshot: Some(snapshot),
                            usage,
                            agy_context,
                        })
                    })
                    .await
                } else if need_usage {
                    spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                        let (usage, epoch, agy_context) =
                            collect_usage_and_agy_context_for_host_with_override(
                                &target_for_poll,
                                agy_cwd_for_poll.as_deref(),
                                override_for_poll.as_deref(),
                            )?;
                        Ok(StatusBarPollOutcome {
                            snapshot: None,
                            usage: Some((usage, epoch)),
                            agy_context,
                        })
                    })
                    .await
                } else {
                    Ok(StatusBarPollOutcome {
                        snapshot: None,
                        usage: None,
                        agy_context: None,
                    })
                };

                let keep_polling = this.update(cx, |shell, cx| {
                    if shell.status_bar_usage_poll_generation != generation {
                        return false;
                    }
                    if !shell.status_bar_needs_usage_polling() {
                        shell.status_bar_usage_poll_task = None;
                        shell.status_bar_usage_poll_host_id = None;
                        if CachedHostUsage::record_success(
                            &mut shell.status_bar_usage_by_host,
                            target_host_id.clone(),
                            UsageCacheState::Missing,
                            current_epoch_secs(),
                            Instant::now(),
                        ) {
                            shell.notify_panels(
                                route_panel_dirty_mask(FrameDirtyInputs {
                                    status_bar_changed: true,
                                    ..Default::default()
                                }),
                                cx,
                            );
                        }
                        return false;
                    }
                    let poll_now = Instant::now();
                    shell
                        .status_bar_agy_context_by_session
                        .retain(|session_id, _| {
                            shell.runtime.controller().session(*session_id).is_some()
                        });
                    match result {
                        Ok(StatusBarPollOutcome {
                            snapshot: maybe_snapshot,
                            usage: maybe_usage,
                            agy_context: next_agy_context,
                        }) => {
                            let mut metrics_changed = false;
                            if let Some(snapshot) = maybe_snapshot {
                                metrics_changed = Self::status_bar_system_metrics_changed(
                                    shell.last_system_metrics_by_host.get(&target_host_id),
                                    &snapshot,
                                );
                                shell
                                    .last_system_metrics_by_host
                                    .insert(target_host_id.clone(), snapshot);
                            }
                            let usage_changed = match maybe_usage {
                                Some((next_state, next_epoch_secs)) => {
                                    CachedHostUsage::record_success(
                                        &mut shell.status_bar_usage_by_host,
                                        target_host_id.clone(),
                                        next_state,
                                        next_epoch_secs,
                                        poll_now,
                                    )
                                }
                                None if !need_usage
                                    && target_host_id == *shell.runtime.local_host_id()
                                    && shell.bridges_config.usage_pill_enabled
                                    && shell.app_settings.status_bar.needs_usage_cache()
                                    && !shell.is_system_monitor_polling_host(&target_host_id) =>
                                {
                                    CachedHostUsage::record_success(
                                        &mut shell.status_bar_usage_by_host,
                                        target_host_id.clone(),
                                        UsageCacheState::Missing,
                                        current_epoch_secs(),
                                        poll_now,
                                    )
                                }
                                None => false,
                            };
                            let mut context_changed = false;
                            let mut telemetry_changed = false;
                            if let Some((polled_session_id, polled_cwd)) = active_agy_target {
                                let still_matching = shell
                                    .runtime
                                    .controller()
                                    .session(polled_session_id)
                                    .is_some_and(|session| {
                                        session.detected_agent
                                            == DetectedAgentKind::GeminiAntigravity
                                            && session
                                                .working_directory
                                                .as_deref()
                                                .map(str::trim)
                                                == Some(polled_cwd.as_str())
                                    });
                                if still_matching {
                                    let prev_ctx = shell
                                        .status_bar_agy_context_by_session
                                        .get(&polled_session_id);
                                    if prev_ctx != next_agy_context.as_ref() {
                                        context_changed = true;
                                        match &next_agy_context {
                                            Some(ctx) => {
                                                shell
                                                    .status_bar_agy_context_by_session
                                                    .insert(polled_session_id, ctx.clone());
                                            }
                                            None => {
                                                shell
                                                    .status_bar_agy_context_by_session
                                                    .remove(&polled_session_id);
                                            }
                                        }
                                    }
                                    let fallback_pct = next_agy_context
                                        .as_ref()
                                        .map(|ctx| ctx.context_used_percent);
                                    let now_ms = shell.elapsed_ms();
                                    match shell.runtime.set_session_fallback_context_percent(
                                        polled_session_id,
                                        fallback_pct,
                                        now_ms,
                                    ) {
                                        Ok(changed) => telemetry_changed = changed,
                                        Err(err) => {
                                            eprintln!(
                                                "owo-mux failed to apply agy fallback context for {polled_session_id}: {err}"
                                            );
                                        }
                                    }
                                }
                            }
                            if metrics_changed || usage_changed || context_changed || telemetry_changed
                            {
                                shell.notify_panels(
                                    route_panel_dirty_mask(FrameDirtyInputs {
                                        chrome_dirty: telemetry_changed,
                                        status_bar_changed: true,
                                        ..Default::default()
                                    }),
                                    cx,
                                );
                            }
                        }
                        Err(err) => {
                            let (changed, log_error) = CachedHostUsage::record_failure(
                                &mut shell.status_bar_usage_by_host,
                                target_host_id.clone(),
                                err.to_string(),
                                current_epoch_secs(),
                                poll_now,
                            );
                            if let Some(message) = log_error {
                                eprintln!(
                                    "owo-mux status bar usage probe failed for `{target_host_id}`: {message}"
                                );
                            }
                            if changed {
                                shell.notify_panels(
                                    route_panel_dirty_mask(FrameDirtyInputs {
                                        status_bar_changed: true,
                                        ..Default::default()
                                    }),
                                    cx,
                                );
                            }
                        }
                    }
                    true
                });
                if !matches!(keep_polling, Ok(true)) {
                    break;
                }
                cx.background_executor().timer(interval).await;
            }
        }));
    }

    /// Applies a partial `NotificationSettingsUpdate`, reconciles active toast timers, persists `settings.json`, and reschedules deadlines (`RULE-027`).
    fn apply_notification_settings_update(
        &mut self,
        update: NotificationSettingsUpdate,
        cx: &mut Context<Self>,
    ) {
        let before = self.app_settings.notifications;
        update.apply_to(&mut self.app_settings.notifications);
        if self.app_settings.notifications == before {
            return;
        }
        let now_ms = self.elapsed_ms();
        self.toasts
            .on_settings_updated(&self.app_settings.notifications, now_ms);
        self.persist_settings_now();
        self.reschedule_deadline_timer(cx);
        cx.notify();
    }

    /// Toggles `notifications.toast_enabled` and persists `settings.json`.
    pub(crate) fn toggle_toast_enabled(&mut self, cx: &mut Context<Self>) {
        let next = !self.app_settings.notifications.toast_enabled;
        self.apply_notification_settings_update(
            NotificationSettingsUpdate {
                toast_enabled: Some(next),
                ..Default::default()
            },
            cx,
        );
    }

    /// Toggles `notifications.bell_enabled` and persists `settings.json`.
    pub(crate) fn toggle_bell_enabled(&mut self, cx: &mut Context<Self>) {
        let next = !self.app_settings.notifications.bell_enabled;
        self.apply_notification_settings_update(
            NotificationSettingsUpdate {
                bell_enabled: Some(next),
                ..Default::default()
            },
            cx,
        );
    }

    /// Switches between auto-dismiss (`true`) and click-to-dismiss (`false`) modes and persists `settings.json`.
    pub(crate) fn set_toast_auto_dismiss(&mut self, auto_dismiss: bool, cx: &mut Context<Self>) {
        self.apply_notification_settings_update(
            NotificationSettingsUpdate {
                auto_dismiss: Some(auto_dismiss),
                ..Default::default()
            },
            cx,
        );
    }

    /// Steps `notifications.auto_dismiss_secs` by signed `delta` (clamped `2..=60`) and persists `settings.json`.
    pub(crate) fn step_toast_auto_dismiss_secs(&mut self, delta: i64, cx: &mut Context<Self>) {
        let next =
            step_toast_auto_dismiss_secs(self.app_settings.notifications.auto_dismiss_secs, delta);
        self.apply_notification_settings_update(
            NotificationSettingsUpdate {
                auto_dismiss_secs: Some(next),
                ..Default::default()
            },
            cx,
        );
    }

    /// Resets `notifications.auto_dismiss_secs` to `DEFAULT_TOAST_AUTO_DISMISS_SECS` (`6 s`) and persists `settings.json`.
    pub(crate) fn reset_toast_auto_dismiss_secs(&mut self, cx: &mut Context<Self>) {
        self.apply_notification_settings_update(
            NotificationSettingsUpdate {
                auto_dismiss_secs: Some(DEFAULT_TOAST_AUTO_DISMISS_SECS),
                ..Default::default()
            },
            cx,
        );
    }

    /// Toggles `notifications.notify_on_attention` and persists `settings.json`.
    pub(crate) fn toggle_notify_on_attention(&mut self, cx: &mut Context<Self>) {
        let next = !self.app_settings.notifications.notify_on_attention;
        self.apply_notification_settings_update(
            NotificationSettingsUpdate {
                notify_on_attention: Some(next),
                ..Default::default()
            },
            cx,
        );
    }

    /// Toggles `notifications.notify_on_error` and persists `settings.json`.
    pub(crate) fn toggle_notify_on_error(&mut self, cx: &mut Context<Self>) {
        let next = !self.app_settings.notifications.notify_on_error;
        self.apply_notification_settings_update(
            NotificationSettingsUpdate {
                notify_on_error: Some(next),
                ..Default::default()
            },
            cx,
        );
    }

    /// Toggles `notifications.notify_on_info` and persists `settings.json`.
    pub(crate) fn toggle_notify_on_info(&mut self, cx: &mut Context<Self>) {
        let next = !self.app_settings.notifications.notify_on_info;
        self.apply_notification_settings_update(
            NotificationSettingsUpdate {
                notify_on_info: Some(next),
                ..Default::default()
            },
            cx,
        );
    }

    /// Sets or clears (`None`) a custom `#RRGGBB` accent override for `kind` and persists `settings.json`.
    pub(crate) fn set_toast_kind_color(
        &mut self,
        kind: ToastKind,
        color: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let spec = match color {
            Some(rgb) => AttentionColorUpdate::Color(rgb & 0x00FF_FFFF),
            None => AttentionColorUpdate::Default,
        };
        let mut patch = NotificationSettingsUpdate::default();
        match kind {
            ToastKind::Info => patch.toast_info_color = Some(spec),
            ToastKind::NeedsAttention => patch.toast_attention_color = Some(spec),
            ToastKind::Error => patch.toast_error_color = Some(spec),
            ToastKind::Success => patch.toast_success_color = Some(spec),
        }
        self.apply_notification_settings_update(patch, cx);
    }

    /// Enqueues a preview toast and optional Bell chime from the Settings window's `Test Toast` button.
    pub(crate) fn send_test_notification_toast(&mut self, cx: &mut Context<Self>) {
        let _ = self.push_toast(
            ToastRequest::new(ToastKind::Success, "Test notification")
                .with_body("Bottom-right toasts and Bell chime are active."),
            cx,
        );
    }

    /// Pushes a toast request through `ToastCenter`, rescheduling the 0 Hz deadline timer when an auto-dismiss deadline becomes active.
    fn push_toast(&mut self, request: ToastRequest, cx: &mut Context<Self>) -> ToastPushOutcome {
        let now_ms = self.elapsed_ms();
        let outcome = self.toasts.push(
            request,
            &self.app_settings.notifications,
            now_ms,
            &mut self.bell_player,
        );
        if outcome.shown {
            self.reschedule_deadline_timer_if_sooner(cx);
            cx.notify();
        }
        outcome
    }

    /// Surfaces any newly recorded `last_error` as a deduplicated bottom-right Error toast (attaching `"Configure"` on Host errors).
    fn sync_last_error_toast(&mut self, now_ms: u64) -> bool {
        if self.last_error == self.last_toasted_error {
            return false;
        }
        self.last_toasted_error = self.last_error.clone();
        let Some(message) = self.last_error.clone() else {
            return false;
        };
        let mut request = ToastRequest::new(ToastKind::Error, "Error")
            .with_body(message.clone())
            .with_dedupe_key(format!("error:{message}"));
        if error_should_offer_configure_hosts(&message) {
            request = request.with_action(ToastActionButton::configure_settings());
        }
        self.toasts
            .push(
                request,
                &self.app_settings.notifications,
                now_ms,
                &mut self.bell_player,
            )
            .shown
    }

    /// Emits deduplicated `Success` toasts + Bell for Tickets that disappeared from `repo`'s open list after a prior sync.
    fn notify_completed_tickets_for_repo(
        &mut self,
        repo: &RepoSlug,
        fresh_open_tickets: &[TicketRecord],
        now_ms: u64,
    ) -> bool {
        if !self.tickets.repo_last_synced_ms.contains_key(repo) {
            return false;
        }
        let completed = detect_completed_tickets(&self.tickets.records, repo, fresh_open_tickets);
        let mut shown_any = false;
        for (ticket_id, number, title) in completed {
            let request =
                ToastRequest::new(ToastKind::Success, format!("Ticket #{number} completed"))
                    .with_body(title)
                    .with_dedupe_key(format!("ticket-done:{ticket_id}"));
            if self
                .toasts
                .push(
                    request,
                    &self.app_settings.notifications,
                    now_ms,
                    &mut self.bell_player,
                )
                .shown
            {
                shown_any = true;
            }
        }
        shown_any
    }

    /// Handles a click on a toast card body: focuses the target Session for `NeedsAttention` toasts and dismisses the toast.
    pub(crate) fn handle_toast_body_click(
        &mut self,
        toast_id: ToastId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(outcome) = self.toasts.click_toast(toast_id) else {
            return;
        };
        self.apply_toast_click_outcome(outcome, window, cx);
        self.reschedule_deadline_timer(cx);
        cx.notify();
    }

    /// Handles a click on a toast card's action button (such as `"Configure"` on Host errors) and dismisses the toast.
    pub(crate) fn handle_toast_action_click(
        &mut self,
        toast_id: ToastId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(outcome) = self.toasts.trigger_toast_action(toast_id) else {
            return;
        };
        self.apply_toast_click_outcome(outcome, window, cx);
        self.reschedule_deadline_timer(cx);
        cx.notify();
    }

    /// Dismisses toast `toast_id` from its `×` button without switching Sessions or opening Settings.
    pub(crate) fn dismiss_toast_by_id(&mut self, toast_id: ToastId, cx: &mut Context<Self>) {
        if self.toasts.dismiss(toast_id) {
            self.reschedule_deadline_timer(cx);
            cx.notify();
        }
    }

    /// Routes a `ToastClickOutcome` to Session focus, Settings window, or Ticket focus (`RULE-027`).
    fn apply_toast_click_outcome(
        &mut self,
        outcome: ToastClickOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            ToastClickOutcome::DismissedOnly => {}
            ToastClickOutcome::FocusSession(session_id) => {
                self.focus_session_by_id(session_id, window, cx);
            }
            ToastClickOutcome::OpenSettings => {
                self.open_settings_window(cx);
            }
        }
    }

    /// Persists a validated remote SSH Host into `config.toml` and hot-registers its live `tmux` backend so it appears immediately in the Sidebar Host carousel.
    pub(crate) fn add_remote_host(
        &mut self,
        config: RemoteHostConfig,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        config.validate().map_err(|err| err.to_string())?;
        if &config.id == self.runtime.local_host_id() {
            return Err(format!(
                "Host ID `{}` conflicts with the local Host.",
                config.id
            ));
        }
        if self
            .runtime
            .controller()
            .hosts()
            .iter()
            .any(|existing| existing.id == config.id)
        {
            return Err(format!("Host `{}` is already configured.", config.id));
        }
        let Some(config_path) = self.host_config_path.clone() else {
            return Err("Unable to resolve ~/.config/owo/mux.toml ($HOME unset).".into());
        };

        let legacy_config_path = OwoMuxConfig::legacy_default_path();
        add_remote_host_to_config_path_with_legacy(
            &config_path,
            legacy_config_path.as_deref(),
            &config,
        )
        .map_err(|err| err.to_string())?;

        let remote_backend = match RemoteTmuxSessionBackend::new_with_wakeup(
            config.clone(),
            self.pty_wakeup_signal.clone(),
        ) {
            Ok(backend) => backend,
            Err(err) => {
                if let Err(rollback_err) =
                    remove_remote_host_from_config_path(&config_path, &config.id)
                {
                    eprintln!(
                        "owo-mux failed to roll back mux.toml for host `{}`: {rollback_err}",
                        config.id
                    );
                }
                return Err(err.to_string());
            }
        };

        let host_id = config.id.clone();
        if let Err(err) = self.runtime.register_host(config.to_host()) {
            let mut backend = remote_backend;
            backend.begin_shutdown();
            spawn_on_qos_queue(ThreadQosClass::Background, move || {
                backend.finish_shutdown();
            })
            .detach();
            if let Err(rollback_err) = remove_remote_host_from_config_path(&config_path, &host_id) {
                eprintln!(
                    "owo-mux failed to roll back mux.toml for host `{host_id}`: {rollback_err}"
                );
            }
            return Err(err.to_string());
        }

        let host_label = config.label.clone();
        self.remote_host_configs.insert(host_id.clone(), config);
        self.pruned_remote_hosts.remove(&host_id);
        self.runtime
            .session_backend_mut()
            .add_remote_host(host_id, remote_backend);
        self.last_error = None;
        self.last_toasted_error = None;
        let _ = self.push_toast(
            ToastRequest::new(ToastKind::Info, format!("Added remote Host {host_label}")),
            cx,
        );
        self.pty_wakeup_signal.signal();
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();
        Ok(())
    }

    /// Removes a configured remote SSH Host from `mux.toml`, detaches its live Sessions and `tmux -C` worker without killing remote panes, and updates the UI immediately.
    pub(crate) fn remove_remote_host(
        &mut self,
        host_id: &HostId,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if host_id == self.runtime.local_host_id() {
            return Err(format!("Cannot remove the local Host `{host_id}`."));
        }
        let is_registered_remote = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .any(|host| &host.id == host_id && matches!(host.kind, HostKind::RemoteSsh { .. }));
        if !is_registered_remote {
            return Err(format!("Remote Host `{host_id}` is not registered."));
        }
        let Some(config_path) = self.host_config_path.clone() else {
            return Err("Unable to resolve ~/.config/owo/mux.toml ($HOME unset).".into());
        };

        let legacy_config_path = OwoMuxConfig::legacy_default_path();
        remove_remote_host_from_config_path_with_legacy(
            &config_path,
            legacy_config_path.as_deref(),
            host_id,
        )
        .map_err(|err| err.to_string())?;

        let detached_session_ids = self
            .runtime
            .unregister_remote_host(host_id)
            .map_err(|err| err.to_string())?;

        self.remote_host_configs.remove(host_id);
        self.status_bar_usage_by_host.remove(host_id);
        self.last_system_metrics_by_host.remove(host_id);
        self.pruned_remote_hosts.remove(host_id);
        self.saved_remote_roster_hosts.remove(host_id);
        self.dismissed_remote_panes.remove(host_id);
        self.unadopted_remote_panes
            .retain(|pane| &pane.host_id != host_id);
        self.pending_remote_sessions
            .retain(|(_, persisted)| &persisted.host_id != host_id);
        self.tickets
            .dir_repo_cache
            .retain(|(cached_host, _), _| cached_host != host_id);
        self.file_index_cache.bump_generation();
        self.remote_artifact_fetch.invalidate();

        if let Some(mut remote) = self
            .runtime
            .session_backend_mut()
            .remove_remote_host(host_id)
        {
            remote.begin_shutdown();
            spawn_on_qos_queue(ThreadQosClass::Background, move || {
                remote.finish_shutdown();
            })
            .detach();
        }

        for session_id in &detached_session_ids {
            self.live_saved_session_slots.remove(session_id);
        }
        self.buddies
            .controller
            .prune_closed_sessions(self.runtime.controller().sessions());
        if !detached_session_ids.is_empty() {
            self.dismiss_transient_overlays();
            self.terminal_selection.clear();
            self.scroll_pixel_remainder = 0.0;
        }

        let fallback_target = self
            .tickets
            .dispatch_launcher
            .as_ref()
            .filter(|launcher| &launcher.selected_host_id == host_id)
            .map(|launcher| (launcher.ticket.repository.clone(), launcher.launching));
        if let Some((repo_slug, was_launching)) = fallback_target
            && let Some(fallback_host) = self.runtime.controller().hosts().first().cloned()
        {
            if was_launching {
                self.tickets.dispatch_generation = self.tickets.dispatch_generation.wrapping_add(1);
            }
            let resolved_root = self
                .tickets
                .resolve_repo_root_for_host(&repo_slug, Some(&fallback_host.kind));
            if let Some(launcher) = self.tickets.dispatch_launcher.as_mut() {
                launcher.launching = false;
                launcher.selected_host_id = fallback_host.id;
                launcher.repo_root = resolved_root;
                launcher.error = None;
                launcher.recompute_preview(&self.tickets.config.agents);
            }
        }

        if self
            .system_monitor
            .as_ref()
            .is_some_and(|monitor| monitor.selected_host_id() == host_id)
        {
            let local_host_id = self.runtime.local_host_id().clone();
            if let Some(monitor) = self.system_monitor.as_mut() {
                monitor.select_host(local_host_id);
            }
            self.restart_system_monitor_poll_task(cx);
        }

        self.cached_snapshot = None;
        self.snapshot_dirty = true;
        self.last_error = None;
        self.sync_active_session_repo(cx);
        self.sync_tickets_to_controller();
        self.persist_sessions_now();
        self.reschedule_deadline_timer(cx);
        cx.notify();
        Ok(())
    }

    /// Synchronizes live preferences and enqueues `self.app_settings` for atomic persistence to `settings.json` (`0o600`) on the coalescing E-core writer.
    fn persist_settings_now(&mut self) {
        self.app_settings.icon_pack = self.buddies.controller.active_pack();
        self.app_settings.theme_preset = self.theme_preset;
        self.app_settings.show_inline_buddies = self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::BuddiesSliver);
        let Some(path) = self.settings_path.as_deref() else {
            return;
        };
        let payload = serialize_app_settings(&self.app_settings);
        self.persistence_worker.enqueue(path.to_path_buf(), payload);
    }

    /// Dismisses the floating Buddy character picker and returns keyboard focus to the terminal.
    pub(crate) fn dismiss_buddy_character_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.buddy_picker = None;
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Applies a Buddy character picker sprite selection or `"Pack Default"` reset to `session_id`,
    /// persists `sessions.json`, closes the picker, and returns keyboard focus to the terminal.
    pub(crate) fn apply_buddy_picker_sprite(
        &mut self,
        session_id: SessionId,
        sprite: BuddySpriteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let outcome = match sprite {
            BuddySpriteCommand::CustomBuddy { id } => {
                self.buddy_picker = None;
                if self.runtime.controller().session(session_id).is_none() {
                    Err(ControlError::Core(CoreError::UnknownSession(session_id)))
                } else if let Some(character) = self.resolve_custom_or_pack_character(&id) {
                    self.buddies
                        .controller
                        .set_custom_character_override(session_id, character);
                    Ok(())
                } else {
                    Err(ControlError::Asset(owo_mux_core::AssetError::NotFound {
                        category: owo_mux_core::AssetCategory::Buddy,
                        id,
                    }))
                }
            }
            other => apply_buddy_picker_sprite(
                self.runtime.controller(),
                &mut self.buddies.controller,
                &mut self.buddy_picker,
                session_id,
                other,
            ),
        };
        match outcome {
            Ok(()) => {
                self.last_error = None;
                self.persist_sessions_now();
                self.reschedule_deadline_timer_if_sooner(cx);
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Commits a non-blank manual Session or Folder rename, persists `sessions.json`, and returns focus to the terminal.
    fn apply_inline_rename_outcome(
        &mut self,
        outcome: InlineSidebarRenameOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            InlineSidebarRenameOutcome::Continue => {}
            InlineSidebarRenameOutcome::Cancel => {
                self.sidebar_rename = None;
                self.focus_handle.focus(window);
            }
            InlineSidebarRenameOutcome::Commit(SidebarRenameTarget::Session(session_id), title) => {
                self.sidebar_rename = None;
                match self.runtime.rename_session(session_id, title) {
                    Ok(()) => {
                        self.last_error = None;
                        self.persist_sessions_now();
                    }
                    Err(CoreError::EmptySessionTitle) => {}
                    Err(err) => {
                        self.last_error = Some(err.to_string());
                    }
                }
                self.focus_handle.focus(window);
            }
            InlineSidebarRenameOutcome::Commit(SidebarRenameTarget::Folder(folder_id), name) => {
                self.sidebar_rename = None;
                match self.runtime.rename_folder(&folder_id, name) {
                    Ok(()) => {
                        self.last_error = None;
                        self.persist_sessions_now();
                    }
                    Err(CoreError::EmptyFolderName) => {}
                    Err(err) => {
                        self.last_error = Some(err.to_string());
                    }
                }
                self.focus_handle.focus(window);
            }
        }
        cx.notify();
    }

    /// Cycles focus to the next Session with unread `NeedsAttention` status and syncs its repository.
    pub(crate) fn jump_next_attention_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_active = self.runtime.controller().active_session_id();
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        if let Some(target_id) = self.runtime.focus_next_attention_session() {
            self.finish_session_focus_change(previous_active != Some(target_id), Some(window), cx);
            cx.notify();
        }
    }

    /// Reconciles `WKWebView` visibility, active resize drag, Dispatch launcher state,
    /// stale Tickets auto-refresh on reveal, and deadline timer rescheduling after right-drawer changes.
    fn sync_right_drawer_side_effects(&mut self, cx: &mut Context<Self>) {
        self.right_drawer_resize.end_drag();
        self.buddy_picker = None;
        self.ambient_sliver.set_picker_open(false);
        let controller = self.runtime.controller();
        let tickets_visible = controller.is_panel_visible(PanelSlot::Tickets);
        let was_tickets_visible = self.tickets_was_visible;
        self.tickets_was_visible = tickets_visible;
        let artifacts_visible = controller.is_panel_visible(PanelSlot::Artifact);
        let was_artifacts_visible = self.artifacts_was_visible;
        self.artifacts_was_visible = artifacts_visible;
        let right_drawer_hidden = controller.active_right_drawer_tab().is_none();
        self.sync_modal_webview_occlusion();
        if right_drawer_hidden {
            self.dismiss_artifact_hover_preview_internal();
        }
        if !tickets_visible && !self.kanban_modal.is_visible() {
            self.tickets.cancel_dispatch();
            self.tickets.dismiss_runbook_popover();
        }
        if !was_tickets_visible && tickets_visible {
            self.maybe_auto_refresh_stale_tickets(cx);
        }
        if !was_artifacts_visible && artifacts_visible {
            self.reconcile_active_session_artifacts(false, cx);
        }
        if !right_drawer_hidden && !self.any_session_needs_attention() {
            self.sidebar_breathing_next_ms = None;
        }
        self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
        self.reschedule_deadline_timer(cx);
    }

    /// Returns the current logical pixel width occupied by the Left Sessions Sidebar (`264.0` or `60.0`).
    fn current_sidebar_width_px(&self) -> f32 {
        sidebar_width_px(self.sidebar_mode)
    }

    /// Runs shared side effects after any `SidebarMode` change: dismisses incompatible overlays,
    /// invalidates the docked Artifact `WKWebView` host, persists `sessions.json`, and reschedules the deadline timer (`RULE-027`).
    fn finish_sidebar_mode_change(&mut self, cx: &mut Context<Self>) {
        dismiss_sidebar_overlays_for_mode(
            self.sidebar_mode,
            &mut self.sidebar_rename,
            &mut self.sidebar_context_menu,
        );
        self.sidebar_drag = None;
        self.terminal_selection.dismiss_context_menu();
        self.ambient_sliver.set_picker_open(false);
        self.artifact_panel.invalidate_bounds();
        self.persist_sessions_now();
        self.reschedule_deadline_timer(cx);
    }

    /// Applies `next_mode` via `apply_sidebar_mode_transition`, running shared side effects when the mode changed
    /// and recording any backend error in `last_error` (`RULE-027`). Returns `true` on success.
    fn set_sidebar_mode(&mut self, next_mode: SidebarMode, cx: &mut Context<Self>) -> bool {
        match apply_sidebar_mode_transition(&mut self.runtime, &mut self.sidebar_mode, next_mode) {
            Ok(changed) => {
                self.last_error = None;
                if changed {
                    self.finish_sidebar_mode_change(cx);
                }
                true
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                false
            }
        }
    }

    /// Toggles the Left Sessions Sidebar between `Expanded` (`264 px`) and `Condensed` (`60 px` icon rail).
    pub(crate) fn toggle_sidebar_condensed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next_mode = self.sidebar_mode.toggle_condensed();
        if self.set_sidebar_mode(next_mode, cx) {
            self.focus_handle.focus(window);
        }
        cx.notify();
    }

    /// Cycles the Left Sidebar (`Expanded` / `Condensed`) and Right Drawer (open / hidden `0 px`)
    /// across all 4 panel layout states (`Cmd+B`), persisting `sidebar_mode` and syncing drawer side effects.
    pub(crate) fn cycle_panel_layout_panels(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.close_confirm_modal.is_some() {
            return;
        }
        let currently_open = self
            .runtime
            .controller()
            .active_right_drawer_tab()
            .is_some();
        let (next_sidebar_mode, next_right_open) =
            cycle_panel_layout(self.sidebar_mode, currently_open);
        let sidebar_ok = if next_sidebar_mode != self.sidebar_mode {
            self.set_sidebar_mode(next_sidebar_mode, cx)
        } else {
            true
        };
        if !sidebar_ok {
            cx.notify();
            return;
        }
        if currently_open != next_right_open {
            self.toggle_right_drawer(window, cx);
        } else {
            self.focus_handle.focus(window);
            cx.notify();
        }
    }

    /// Begins a right-drawer width drag on single-click or hides the Context Drawer completely (`0 px`) on double-click.
    pub(crate) fn handle_right_drawer_resize_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active_tab) = self.runtime.controller().active_right_drawer_tab() else {
            return;
        };
        self.dismiss_transient_overlays();
        self.terminal_selection.end_drag();

        if event.click_count >= 2 {
            self.right_drawer_resize.end_drag();
            self.toggle_right_drawer(window, cx);
            return;
        }

        let viewport_width_px = f32::from(window.viewport_size().width);
        let sidebar_width_px = self.current_sidebar_width_px();
        match self.right_drawer_resize.handle_divider_mouse_down(
            active_tab,
            f32::from(event.position.x),
            event.click_count,
            viewport_width_px,
            sidebar_width_px,
        ) {
            ResizeDividerMouseDownOutcome::StartedDrag => {}
            ResizeDividerMouseDownOutcome::ResetToDefault => {
                self.artifact_panel.invalidate_bounds();
                self.focus_handle.focus(window);
            }
            ResizeDividerMouseDownOutcome::Ignored => {
                self.artifact_panel.invalidate_bounds();
            }
        }
        cx.notify();
    }

    /// Hides the unified right drawer completely (`0 px`) or reopens it on its last active tab.
    pub(crate) fn toggle_right_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.effective_speak_transcripts_enabled() {
            self.runtime.reset_last_right_drawer_tab_if_transcripts();
        }
        match self.runtime.toggle_right_drawer() {
            Ok(active_tab) => {
                self.last_error = None;
                self.sync_right_drawer_side_effects(cx);
                if active_tab == Some(RightDrawerTab::Transcripts)
                    && self.should_probe_speak_bridge()
                {
                    self.refresh_speak_transcripts_inner(false, false, cx);
                    self.reschedule_deadline_timer_if_sooner(cx);
                }
                if active_tab != Some(RightDrawerTab::Artifact) {
                    self.focus_handle.focus(window);
                }
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// Returns `true` when the `OwO Speak` `Dictation` right-drawer tab is currently open and active.
    fn is_speak_tab_active(&self) -> bool {
        self.active_context_override.is_none()
            && self.runtime.controller().active_right_drawer_tab()
                == Some(RightDrawerTab::Transcripts)
    }

    /// Passively checks whether `OwO Speak` is locally installed (zero network, zero socket connects).
    fn probe_speak_installed_passive(&self) -> bool {
        let home = std::env::var("HOME").ok().map(PathBuf::from);
        let current_exe = std::env::current_exe().ok();
        detect_owo_speak_installed(
            home.as_deref(),
            current_exe.as_deref(),
            self.bridges_config.speak_socket_path.as_deref(),
        )
    }

    /// Passively checks whether `OwO Control.app` is locally installed (zero network).
    fn probe_control_installed_passive(&self) -> bool {
        let home = std::env::var("HOME").ok().map(PathBuf::from);
        let current_exe = std::env::current_exe().ok();
        detect_owo_control_installed(home.as_deref(), current_exe.as_deref())
    }

    /// Captures a metadata-only `SpeakStoreFingerprint` via `fs::symlink_metadata` (zero plaintext reads).
    fn probe_speak_fingerprint_passive(&self) -> SpeakStoreFingerprint {
        let home = std::env::var("HOME").ok().map(PathBuf::from);
        probe_speak_store_fingerprint(
            home.as_deref(),
            self.bridges_config.speak_socket_path.as_deref(),
        )
    }

    /// Passively re-probes local install status for all four OwO sibling add-ons and reconciles Speak/Control state.
    fn refresh_local_addon_statuses(&mut self, cx: &mut Context<Self>) {
        if self.sim_mode {
            return;
        }
        let home = std::env::var("HOME").ok().map(PathBuf::from);
        let current_exe = std::env::current_exe().ok();
        let prev_flags = self.addons_state.installed_flags;
        self.addons_state.refresh_installed_statuses(
            home.as_deref(),
            current_exe.as_deref(),
            self.bridges_config.speak_socket_path.as_deref(),
        );
        self.speak_last_install_probe_ms = Some(self.elapsed_ms());
        let speak_now = self.addons_state.is_installed(OwOAddonId::Speak);
        self.reconcile_speak_installed(speak_now, cx);
        if self.addons_state.installed_flags != prev_flags {
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        }
    }

    /// Applies an updated passive `speak_installed` detection result, clearing or warming the `OwO Speak` bridge cleanly.
    fn reconcile_speak_installed(&mut self, installed: bool, cx: &mut Context<Self>) {
        self.addons_state.set_installed(OwOAddonId::Speak, installed);
        if self.speak_installed == installed {
            return;
        }
        let was_probing = self.should_probe_speak_bridge();
        self.speak_installed = installed;
        let now_probing = self.should_probe_speak_bridge();
        if was_probing && !now_probing {
            self.speak_fetch_task = None;
            self.speak_fetch_in_flight = false;
            self.speak_last_fingerprint = None;
            self.transcripts_panel.clear();
        } else if !was_probing && now_probing {
            self.refresh_speak_transcripts_inner(false, false, cx);
        }
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
    }

    /// Clears cached `OwO Speak` transcript/snippet state and switches off the `Dictation` tab if it was open.
    fn clear_disabled_speak_tab_state(&mut self, cx: &mut Context<Self>) {
        self.speak_fetch_task = None;
        self.speak_fetch_in_flight = false;
        self.speak_last_fingerprint = None;
        self.transcripts_panel.clear();
        self.runtime.reset_last_right_drawer_tab_if_transcripts();
        if self.active_context_override.is_none()
            && self.runtime.controller().active_right_drawer_tab()
                == Some(RightDrawerTab::Transcripts)
        {
            if let Err(err) = self
                .runtime
                .select_right_drawer_tab(RightDrawerTab::Tickets)
            {
                self.last_error = Some(err.to_string());
            } else {
                self.sync_right_drawer_side_effects(cx);
            }
        }
    }

    /// Runs periodic passive install detection, metadata fingerprint change checks, and silent E-core refreshes.
    fn tick_speak_live_refresh(&mut self, now_ms: u64, cx: &mut Context<Self>) {
        if self.sim_mode {
            return;
        }
        let tab_active = self.is_speak_tab_active();
        if !tab_active
            && self
                .speak_last_install_probe_ms
                .is_none_or(|last| now_ms.saturating_sub(last) >= SPEAK_BG_PROBE_INTERVAL_MS)
        {
            self.speak_last_install_probe_ms = Some(now_ms);
            let speak_now = self.probe_speak_installed_passive();
            self.reconcile_speak_installed(speak_now, cx);
            let control_now = self.probe_control_installed_passive();
            if self.addons_state.is_installed(OwOAddonId::Control) != control_now {
                self.addons_state
                    .set_installed(OwOAddonId::Control, control_now);
                self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            }
        }

        let probe_enabled = self.should_probe_speak_bridge();
        match evaluate_speak_refresh_tick(
            tab_active,
            probe_enabled,
            self.speak_fetch_in_flight,
            self.speak_last_fingerprint_check_ms,
            self.speak_last_full_poll_ms,
            now_ms,
        ) {
            SpeakRefreshDecision::None => {}
            SpeakRefreshDecision::CheckFingerprint => {
                self.speak_last_fingerprint_check_ms = Some(now_ms);
                let next_fp = self.probe_speak_fingerprint_passive();
                if self.speak_last_fingerprint != Some(next_fp) {
                    self.speak_last_fingerprint = Some(next_fp);
                    self.refresh_speak_transcripts_inner(false, false, cx);
                }
            }
            SpeakRefreshDecision::FullRefresh => {
                self.speak_last_fingerprint_check_ms = Some(now_ms);
                self.speak_last_fingerprint = Some(self.probe_speak_fingerprint_passive());
                self.refresh_speak_transcripts_inner(false, false, cx);
            }
        }
    }

    /// Returns `true` when the `Dictation` Context Tile is visible (`Auto` and `Always` show it; only `Hidden` hides it).
    const fn effective_speak_transcripts_enabled(&self) -> bool {
        resolve_speak_tab_enabled(
            self.app_settings.speak_tab_mode,
            self.bridges_config.speak_tab_mode,
            self.speak_installed,
        )
    }

    /// Returns `true` strictly when `Dictation` is visible AND `OwO Speak` is locally installed (zero IPC when absent).
    const fn should_probe_speak_bridge(&self) -> bool {
        should_probe_speak_bridge(
            self.effective_speak_transcripts_enabled(),
            self.speak_installed,
        )
    }

    /// Returns `true` when the `OwO Control` Context Tile is visible in the flush top tile grid
    /// (only when locally installed and not hidden, since standalone `OwO Control.app` is retired).
    const fn effective_control_tile_visible(&self) -> bool {
        !self.app_settings.control_tile_hidden
            && self.addons_state.is_installed(OwOAddonId::Control)
    }

    /// Sets the persisted `OwO Speak` `Dictation` tile visibility mode (`Auto`, `Always`, or `Hidden`).
    pub(crate) fn set_speak_tab_mode(
        &mut self,
        mode: SpeakTabMode,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.app_settings.speak_tab_mode = mode;
        self.app_settings.speak_transcripts_tab = matches!(mode, SpeakTabMode::Always);
        if mode != SpeakTabMode::Hidden && !self.sim_mode {
            let installed = self.probe_speak_installed_passive();
            self.speak_installed = installed;
            self.addons_state.set_installed(OwOAddonId::Speak, installed);
            self.speak_last_install_probe_ms = Some(self.elapsed_ms());
        }
        let now_visible = self.effective_speak_transcripts_enabled();
        if !now_visible {
            self.clear_disabled_speak_tab_state(cx);
            if let Some(main_window) = window {
                self.focus_handle.focus(main_window);
            }
        } else if mode == SpeakTabMode::Always {
            self.active_context_override = None;
            match self
                .runtime
                .select_right_drawer_tab(RightDrawerTab::Transcripts)
            {
                Ok(()) => {
                    self.last_error = None;
                    self.sync_right_drawer_side_effects(cx);
                    if self.should_probe_speak_bridge() {
                        self.refresh_speak_transcripts_inner(true, true, cx);
                    }
                    if let Some(main_window) = window {
                        self.focus_handle.focus(main_window);
                    }
                }
                Err(err) => {
                    self.last_error = Some(err.to_string());
                }
            }
        } else if self.should_probe_speak_bridge() {
            self.refresh_speak_transcripts_inner(false, false, cx);
        }
        self.persist_settings_now();
        self.sync_modal_webview_occlusion();
        self.reschedule_deadline_timer_if_sooner(cx);
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        cx.notify();
    }

    /// Hides the Context Tile for `addon` (`Speak` or `Control`), persists `settings.json`, and switches back to `Tickets`.
    pub(crate) fn disable_context_tile(
        &mut self,
        addon: OwOAddonId,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        match addon {
            OwOAddonId::Speak => {
                self.set_speak_tab_mode(SpeakTabMode::Hidden, window, cx);
            }
            OwOAddonId::Control => {
                self.app_settings.control_tile_hidden = true;
                if self.active_context_override == Some(ContextPluginId::Control) {
                    self.active_context_override = None;
                    if let Err(err) = self
                        .runtime
                        .select_right_drawer_tab(RightDrawerTab::Tickets)
                    {
                        self.last_error = Some(err.to_string());
                    } else {
                        self.sync_right_drawer_side_effects(cx);
                    }
                }
                if let Some(main_window) = window {
                    self.focus_handle.focus(main_window);
                }
                self.persist_settings_now();
                self.sync_modal_webview_occlusion();
                self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                cx.notify();
            }
            OwOAddonId::Hardware | OwOAddonId::Harness => {}
        }
    }

    /// Re-enables a previously hidden Context Tile (`Speak` or `Control`) and persists `settings.json`.
    pub(crate) fn enable_context_tile(&mut self, addon: OwOAddonId, cx: &mut Context<Self>) {
        match addon {
            OwOAddonId::Speak => {
                self.bridges_config.speak_tab_mode = SpeakTabMode::Auto;
                self.set_speak_tab_mode(SpeakTabMode::Auto, None, cx);
            }
            OwOAddonId::Control => {
                self.app_settings.control_tile_hidden = false;
                self.persist_settings_now();
                self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                cx.notify();
            }
            OwOAddonId::Hardware | OwOAddonId::Harness => {}
        }
    }

    /// Toggles the inline `Learn more` detail disclosure for `addon` (zero popup modals).
    pub(crate) fn toggle_addon_learn_more(&mut self, addon: OwOAddonId, cx: &mut Context<Self>) {
        self.addons_state.toggle_learn_more(addon);
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        cx.notify();
    }

    /// Launches `OwO Control.app` via explicit argv on an Apple Silicon E-core worker.
    pub(crate) fn open_owo_control_app(&mut self, cx: &mut Context<Self>) {
        if self.sim_mode {
            return;
        }
        self.addons_state.set_last_error(OwOAddonId::Control, None);
        cx.spawn(async move |this, cx| {
            let outcome = spawn_on_qos_queue(ThreadQosClass::Utility, || {
                let output = std::process::Command::new("/usr/bin/open")
                    .args(["-a", "OwO Control"])
                    .output()
                    .map_err(|err| format!("failed to launch OwO Control: {err}"))?;
                if output.status.success() {
                    Ok(())
                } else {
                    Err(sanitize_lifecycle_error_output(
                        &output.stderr,
                        &output.stdout,
                        "OwO Control failed to open",
                    ))
                }
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                match outcome {
                    Ok(()) => {
                        shell.push_toast(
                            ToastRequest::new(ToastKind::Info, "Opened OwO Control"),
                            cx,
                        );
                    }
                    Err(msg) => {
                        shell
                            .addons_state
                            .set_last_error(OwOAddonId::Control, Some(msg.clone()));
                        shell.push_toast(ToastRequest::new(ToastKind::Error, msg), cx);
                    }
                }
                shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Executes automatic background `Install` or `Uninstall` for `addon` on Apple Silicon E-cores (`ThreadQosClass::Utility`)
    /// using strictly explicit static argv (`owo` CLI when present, else `brew`, NEVER `sh -c`).
    pub(crate) fn run_addon_lifecycle_action(
        &mut self,
        addon: OwOAddonId,
        action: AddonLifecycleAction,
        cx: &mut Context<Self>,
    ) {
        if self.addons_state.busy_action(addon).is_some() {
            return;
        }
        if self.sim_mode {
            return;
        }
        self.addons_state.set_busy(addon, Some(action));
        self.addons_state.set_last_error(addon, None);
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        cx.notify();

        let slot_idx = match addon {
            OwOAddonId::Speak => 0,
            OwOAddonId::Control => 1,
            OwOAddonId::Hardware => 2,
            OwOAddonId::Harness => 3,
        };
        let task = cx.spawn(async move |this, cx| {
            let outcome = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                let homebrew_dirs = ["/opt/homebrew/bin", "/usr/local/bin"];
                let owo_bin = resolve_executable_path("owo", &homebrew_dirs);
                let cmd = resolve_addon_lifecycle_command(addon, action, owo_bin.is_some());
                let resolved_program = if let Some(path) = owo_bin {
                    path
                } else {
                    match resolve_executable_path(cmd.program, &homebrew_dirs) {
                        Some(path) => path,
                        None => {
                            return Err(
                                "Homebrew (`brew`) not found. Install Homebrew or open Learn more for offline .dmg install."
                                    .to_string(),
                            );
                        }
                    }
                };
                let output = build_addon_lifecycle_process(&resolved_program, cmd.program, cmd.args)
                    .output()
                    .map_err(|err| format!("failed to run `{}`: {err}", cmd.program))?;
                if output.status.success() {
                    Ok(())
                } else {
                    let fallback = format!(
                        "`{}` exited with status {}",
                        cmd.program,
                        output
                            .status
                            .code()
                            .map_or_else(|| "signal".to_string(), |code| code.to_string())
                    );
                    Err(sanitize_lifecycle_error_output(
                        &output.stderr,
                        &output.stdout,
                        &fallback,
                    ))
                }
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                shell.addons_state.set_busy(addon, None);
                shell.addon_lifecycle_tasks[slot_idx] = None;
                shell.refresh_local_addon_statuses(cx);
                match outcome {
                    Ok(()) => {
                        shell.addons_state.set_last_error(addon, None);
                        if addon == OwOAddonId::Speak {
                            match action {
                                AddonLifecycleAction::Install => {
                                    if shell.should_probe_speak_bridge() {
                                        shell.refresh_speak_transcripts_inner(true, false, cx);
                                    }
                                }
                                AddonLifecycleAction::Uninstall => {
                                    shell.speak_fetch_task = None;
                                    shell.speak_fetch_in_flight = false;
                                    shell.speak_last_fingerprint = None;
                                    shell.transcripts_panel.clear();
                                }
                            }
                        }
                        shell.push_toast(
                            ToastRequest::new(
                                ToastKind::Success,
                                format!("{} {}", action.completed_verb(), addon.display_name()),
                            ),
                            cx,
                        );
                    }
                    Err(err_msg) => {
                        shell
                            .addons_state
                            .set_last_error(addon, Some(err_msg.clone()));
                        let verb = match action {
                            AddonLifecycleAction::Install => "install",
                            AddonLifecycleAction::Uninstall => "uninstall",
                        };
                        shell.push_toast(
                            ToastRequest::new(
                                ToastKind::Error,
                                format!("Failed to {verb} {}: {err_msg}", addon.display_name()),
                            ),
                            cx,
                        );
                    }
                }
                shell.reschedule_deadline_timer_if_sooner(cx);
                shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                cx.notify();
            });
        });
        self.addon_lifecycle_tasks[slot_idx] = Some(task);
    }

    /// Builds a hardened `UnixSpeakBridgeClient` resolved from `$HOME` and `[bridges] speak_socket_path`.
    fn build_speak_client(&self) -> Option<UnixSpeakBridgeClient> {
        let home = std::env::var("HOME").ok()?;
        if home.trim().is_empty() {
            return None;
        }
        Some(UnixSpeakBridgeClient::from_home(
            Path::new(&home),
            self.bridges_config.speak_socket_path.as_deref(),
        ))
    }

    /// Runs an explicit or silent flicker-free E-core `OwO Speak` refresh over `0600` `control.sock`.
    fn refresh_speak_transcripts_inner(
        &mut self,
        explicit: bool,
        force_refresh_detail: bool,
        cx: &mut Context<Self>,
    ) {
        if self.sim_mode {
            return;
        }
        if !self.should_probe_speak_bridge() {
            self.transcripts_panel.clear();
            self.speak_fetch_task = None;
            self.speak_fetch_in_flight = false;
            return;
        }
        if !explicit && self.speak_fetch_in_flight {
            return;
        }
        let now_ms = self.elapsed_ms();
        self.speak_last_full_poll_ms = Some(now_ms);
        self.speak_last_fingerprint_check_ms = Some(now_ms);
        self.speak_last_fingerprint = Some(self.probe_speak_fingerprint_passive());

        let Some(client) = self.build_speak_client() else {
            self.transcripts_panel.loading = false;
            self.transcripts_panel.status = None;
            self.transcripts_panel.unavailable_message =
                Some("HOME directory unavailable for OwO Speak control.sock".to_string());
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            return;
        };
        let had_data = self.transcripts_panel.has_loaded_data();
        let open_detail_key = self
            .transcripts_panel
            .selected_detail
            .as_ref()
            .map(|detail| (detail.id.clone(), detail.updated_at_unix_ms));

        self.transcripts_panel.generation = self.transcripts_panel.generation.wrapping_add(1);
        let generation = self.transcripts_panel.generation;
        self.speak_fetch_in_flight = true;
        if !had_data {
            self.transcripts_panel.loading = true;
            self.transcripts_panel.security_error = None;
            self.transcripts_panel.unavailable_message = None;
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        }

        self.speak_fetch_task = Some(cx.spawn(async move |this, cx| {
            let outcome = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                let status = client.fetch_status()?;
                let page = client.list_transcripts(0, DEFAULT_SPEAK_LIST_LIMIT)?;
                let snippets = client.list_snippets().unwrap_or_default();
                let refreshed_detail =
                    if let Some((open_id, prev_updated_ms)) = open_detail_key {
                        let summary_changed = page
                            .transcripts
                            .iter()
                            .find(|item| item.id == open_id)
                            .is_some_and(|item| item.updated_at_unix_ms != prev_updated_ms);
                        let status_newer = status
                            .latest_updated_at_unix_ms
                            .is_some_and(|latest| latest > prev_updated_ms);
                        if force_refresh_detail || summary_changed || status_newer {
                            client.get_transcript(&open_id).ok()
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                Ok::<_, SpeakBridgeError>((status, page, snippets, refreshed_detail))
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                if shell.transcripts_panel.generation != generation {
                    return;
                }
                shell.speak_fetch_in_flight = false;
                if !shell.should_probe_speak_bridge() {
                    return;
                }
                shell.transcripts_panel.loading = false;
                match outcome {
                    Ok((status, page, snippets, refreshed_detail)) => {
                        shell.transcripts_panel.status = Some(status);
                        shell.transcripts_panel.transcripts = page.transcripts;
                        shell.transcripts_panel.snippets = snippets;
                        if let Some(updated_detail) = refreshed_detail
                            && shell
                                .transcripts_panel
                                .selected_detail
                                .as_ref()
                                .is_some_and(|cur| cur.id == updated_detail.id)
                        {
                            shell.transcripts_panel.selected_detail = Some(updated_detail);
                        }
                        shell.transcripts_panel.unavailable_message = None;
                        shell.transcripts_panel.security_error = None;
                    }
                    Err(SpeakBridgeError::Unavailable(msg)) => {
                        shell.transcripts_panel.status = None;
                        shell.transcripts_panel.transcripts.clear();
                        shell.transcripts_panel.snippets.clear();
                        shell.transcripts_panel.selected_detail = None;
                        shell.transcripts_panel.unavailable_message = Some(msg);
                        shell.transcripts_panel.security_error = None;
                    }
                    Err(SpeakBridgeError::SecurityViolation(msg)) => {
                        shell.transcripts_panel.status = None;
                        shell.transcripts_panel.transcripts.clear();
                        shell.transcripts_panel.snippets.clear();
                        shell.transcripts_panel.selected_detail = None;
                        shell.transcripts_panel.security_error = Some(msg);
                    }
                    Err(err) => {
                        shell.transcripts_panel.status = None;
                        shell.transcripts_panel.selected_detail = None;
                        shell.transcripts_panel.unavailable_message = Some(err.to_string());
                    }
                }
                shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                shell.reschedule_deadline_timer_if_sooner(cx);
            });
        }));
    }

    /// Fetches a single decrypted `OwO Speak` transcript over `control.sock` on Apple Silicon E-cores.
    pub(crate) fn open_speak_transcript(&mut self, id: String, cx: &mut Context<Self>) {
        if self.sim_mode || !self.should_probe_speak_bridge() {
            return;
        }
        let Some(client) = self.build_speak_client() else {
            return;
        };
        self.transcripts_panel.generation = self.transcripts_panel.generation.wrapping_add(1);
        let generation = self.transcripts_panel.generation;
        self.speak_fetch_in_flight = true;
        self.transcripts_panel.loading = true;
        self.transcripts_panel.unavailable_message = None;
        self.transcripts_panel.security_error = None;
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);

        self.speak_fetch_task = Some(cx.spawn(async move |this, cx| {
            let outcome =
                spawn_on_qos_queue(ThreadQosClass::Utility, move || client.get_transcript(&id))
                    .await;

            let _ = this.update(cx, |shell, cx| {
                if shell.transcripts_panel.generation != generation {
                    return;
                }
                shell.speak_fetch_in_flight = false;
                if !shell.should_probe_speak_bridge() {
                    return;
                }
                shell.transcripts_panel.loading = false;
                match outcome {
                    Ok(detail) => {
                        shell.transcripts_panel.selected_detail = Some(detail);
                        shell.transcripts_panel.security_error = None;
                        shell.transcripts_panel.unavailable_message = None;
                    }
                    Err(SpeakBridgeError::Unavailable(msg)) => {
                        shell.transcripts_panel.status = None;
                        shell.transcripts_panel.transcripts.clear();
                        shell.transcripts_panel.snippets.clear();
                        shell.transcripts_panel.selected_detail = None;
                        shell.transcripts_panel.unavailable_message = Some(msg);
                        shell.transcripts_panel.security_error = None;
                    }
                    Err(SpeakBridgeError::SecurityViolation(msg)) => {
                        shell.transcripts_panel.status = None;
                        shell.transcripts_panel.transcripts.clear();
                        shell.transcripts_panel.snippets.clear();
                        shell.transcripts_panel.selected_detail = None;
                        shell.transcripts_panel.security_error = Some(msg);
                    }
                    Err(err) => {
                        shell.transcripts_panel.selected_detail = None;
                        shell.transcripts_panel.unavailable_message = Some(err.to_string());
                    }
                }
                shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            });
        }));
    }

    /// Switches the active filter tab inside the `Dictation` drawer (`All`, `Dictations`, `Meetings`, `Snippets`).
    pub(crate) fn select_speak_filter_tab(&mut self, tab: SpeakFilterTab, cx: &mut Context<Self>) {
        self.transcripts_panel.set_filter_tab(tab);
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
    }

    /// Closes the open transcript detail viewer, cancels any in-flight detail fetch, and returns to the list.
    pub(crate) fn close_speak_transcript_detail(&mut self, cx: &mut Context<Self>) {
        self.transcripts_panel.generation = self.transcripts_panel.generation.wrapping_add(1);
        self.speak_fetch_task = None;
        self.speak_fetch_in_flight = false;
        self.transcripts_panel.loading = false;
        self.transcripts_panel.close_detail();
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
    }

    /// Copies read-only `OwO Speak` text (transcript or Sentinel Snippet) to the macOS clipboard with toast feedback.
    pub(crate) fn copy_speak_text(
        &mut self,
        text: String,
        toast_title: &'static str,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.push_toast(ToastRequest::new(ToastKind::Success, toast_title), cx);
        cx.notify();
    }

    /// Pre-types sanitized `OwO Speak` text into the active terminal via `execute_send_keys` with `enter: false` (never auto-executing).
    pub(crate) fn insert_speak_text_into_active_terminal(
        &mut self,
        text: String,
        toast_title: &'static str,
        cx: &mut Context<Self>,
    ) {
        let sanitized = sanitize_speak_terminal_insert_text(&text);
        if sanitized.is_empty() {
            self.push_toast(
                ToastRequest::new(ToastKind::Info, "Nothing to insert into terminal"),
                cx,
            );
            cx.notify();
            return;
        }
        match execute_send_keys(&mut self.runtime, None, sanitized, &[], false, true) {
            Ok(_) => {
                self.snapshot_dirty = true;
                self.push_toast(ToastRequest::new(ToastKind::Success, toast_title), cx);
            }
            Err(err) => {
                self.push_toast(
                    ToastRequest::new(
                        ToastKind::Error,
                        format!("Could not insert into terminal: {err}"),
                    ),
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// Selects a Context Drawer plugin tile (`Tickets`, `Artifacts`, `Dictation`, `Control`, or a registered `Wasm` plugin),
    /// ensuring the Context Drawer is open and synchronizing drawer side effects cleanly.
    pub(crate) fn select_context_plugin(
        &mut self,
        plugin: ContextPluginId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match plugin {
            ContextPluginId::Tickets => {
                self.select_right_drawer_tab(RightDrawerTab::Tickets, window, cx);
            }
            ContextPluginId::Artifacts => {
                self.select_right_drawer_tab(RightDrawerTab::Artifact, window, cx);
            }
            ContextPluginId::Dictation => {
                self.select_right_drawer_tab(RightDrawerTab::Transcripts, window, cx);
            }
            ContextPluginId::Control => {
                if !self.effective_control_tile_visible() {
                    return;
                }
                self.active_context_override = Some(ContextPluginId::Control);
                if self.runtime.controller().active_right_drawer_tab().is_none()
                    && let Err(err) = self
                        .runtime
                        .select_right_drawer_tab(RightDrawerTab::Tickets)
                {
                    self.last_error = Some(err.to_string());
                    cx.notify();
                    return;
                }
                self.last_error = None;
                self.sync_right_drawer_side_effects(cx);
                self.sync_modal_webview_occlusion();
                self.focus_handle.focus(window);
                cx.notify();
            }
            ContextPluginId::Wasm(panel_id) => {
                if !self.registered_wasm_panels.contains_key(&panel_id) {
                    return;
                }
                self.active_context_override = Some(ContextPluginId::Wasm(panel_id));
                if self.runtime.controller().active_right_drawer_tab().is_none()
                    && let Err(err) = self
                        .runtime
                        .select_right_drawer_tab(RightDrawerTab::Artifact)
                {
                    self.last_error = Some(err.to_string());
                    cx.notify();
                    return;
                }
                self.last_error = None;
                self.sync_right_drawer_side_effects(cx);
                self.sync_modal_webview_occlusion();
                self.focus_handle.focus(window);
                cx.notify();
            }
        }
    }

    /// Opens the unified right drawer on `tab` (`Tickets`, `Artifacts`, or `Dictation`), hiding sibling tabs cleanly.
    pub(crate) fn select_right_drawer_tab(
        &mut self,
        tab: RightDrawerTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_context_override = None;
        let effective_tab =
            if tab == RightDrawerTab::Transcripts && !self.effective_speak_transcripts_enabled() {
                RightDrawerTab::Tickets
            } else {
                tab
            };
        match self.runtime.select_right_drawer_tab(effective_tab) {
            Ok(()) => {
                self.last_error = None;
                self.sync_right_drawer_side_effects(cx);
                if effective_tab == RightDrawerTab::Transcripts && self.should_probe_speak_bridge()
                {
                    self.refresh_speak_transcripts_inner(false, false, cx);
                    self.reschedule_deadline_timer_if_sooner(cx);
                }
                if effective_tab != RightDrawerTab::Artifact {
                    self.focus_handle.focus(window);
                }
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// Toggles the `Tickets` tab inside the unified right drawer (`Cmd+Shift+T`).
    pub(crate) fn toggle_tickets_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_context_override = None;
        match self.runtime.toggle_panel(PanelSlot::Tickets) {
            Ok(_) => {
                self.last_error = None;
                self.sync_right_drawer_side_effects(cx);
                self.focus_handle.focus(window);
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// Applies a `TicketFilter` to `self.tickets`, refreshing the active repo when `CurrentRepo` is selected (`RULE-027`).
    fn apply_ticket_filter(&mut self, filter: TicketFilter, cx: &mut Context<Self>) {
        let switched_to_current_repo =
            filter == TicketFilter::CurrentRepo && self.tickets.filter != TicketFilter::CurrentRepo;
        self.tickets.filter = filter;
        if filter == TicketFilter::CurrentRepo {
            self.refresh_active_session_cwd_and_repo(switched_to_current_repo, cx);
        } else {
            self.tickets.rebuild_grouped(self.runtime.controller());
            let active_key = self.active_session_lookup_key();
            self.tickets.update_loading_flag(active_key.as_ref());
            self.reschedule_deadline_timer(cx);
        }
    }

    /// Dismisses any transient coordinated-Dispatch status notice banner inside the Tickets UI.
    pub(crate) fn dismiss_ticket_dispatch_notice(&mut self, cx: &mut Context<Self>) {
        if self.tickets.dispatch_notice.take().is_some() {
            cx.notify();
        }
    }

    /// Sends a coordinated `/ticket-runbook` sub-agent dispatch prompt into the currently active driver Session
    /// via bracketed paste followed by a separate delayed `\r` submit write, without overwriting `linked_ticket_id`.
    #[expect(
        dead_code,
        reason = "Retained intact while Tickets UI Dispatch buttons are removed (#174)"
    )]
    pub(crate) fn dispatch_ticket_to_active_session(
        &mut self,
        record: TicketRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active_session_id) = self.runtime.controller().active_session_id() else {
            self.tickets.dispatch_notice = Some(format!(
                "Open a Session first to dispatch #{}",
                record.number
            ));
            cx.notify();
            return;
        };

        if !self
            .in_flight_coordinated_dispatches
            .insert(active_session_id)
        {
            self.tickets.dispatch_notice = Some(format!(
                "Dispatch already submitting to active Session; retry #{} in a moment",
                record.number
            ));
            cx.notify();
            return;
        }

        let prompt = build_ticket_dispatch_prompt(&record);
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        if let Err(err) = self
            .runtime
            .send_paste_to_session(active_session_id, &prompt)
        {
            self.in_flight_coordinated_dispatches
                .remove(&active_session_id);
            self.tickets.dispatch_notice = Some(format!(
                "Failed to dispatch #{} to active Session: {err}",
                record.number
            ));
            cx.notify();
            return;
        }

        self.tickets.dispatch_notice = None;
        self.snapshot_dirty = true;
        self.terminal_selection.clear();
        self.close_ticket_detail(window, cx);
        self.close_tickets_kanban(window, cx);
        self.focus_handle.focus(window);
        self.reschedule_deadline_timer_if_sooner(cx);

        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(COORDINATED_DISPATCH_SUBMIT_DELAY)
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell
                    .in_flight_coordinated_dispatches
                    .remove(&active_session_id);
                if shell
                    .runtime
                    .controller()
                    .session(active_session_id)
                    .is_none()
                {
                    return;
                }
                shell.runtime.set_timestamp_ms(shell.elapsed_ms());
                match shell.runtime.send_raw_input(active_session_id, b"\r") {
                    Ok(()) => {
                        shell.snapshot_dirty = true;
                        shell.reschedule_deadline_timer_if_sooner(cx);
                        cx.notify();
                    }
                    Err(err) => {
                        shell.tickets.dispatch_notice = Some(format!(
                            "Failed to submit dispatch for #{}: {err}",
                            record.number
                        ));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Focuses the live Session linked to `ticket_id`, surfacing any lookup error in the Tickets Panel banner.
    pub(crate) fn focus_ticket_by_id(
        &mut self,
        ticket_id: &TicketId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_active = self.runtime.controller().active_session_id();
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        match self.runtime.focus_ticket_session(ticket_id) {
            Ok(target_id) => {
                self.tickets.status_error = None;
                self.finish_session_focus_change(
                    previous_active != Some(target_id),
                    Some(window),
                    cx,
                );
            }
            Err(err) => {
                self.tickets.status_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// Opens the Enter-to-go Dispatch launcher for `ticket`, or focuses its existing Session if already linked so Tickets are never dispatched twice.
    pub(crate) fn open_dispatch_launcher(
        &mut self,
        ticket: TicketRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .tickets
            .dispatch_launcher
            .as_ref()
            .is_some_and(|launcher| launcher.launching)
        {
            return;
        }
        if self
            .runtime
            .controller()
            .linked_sessions_by_ticket()
            .contains_key(&ticket.id)
        {
            if self.kanban_modal.is_interactive() {
                self.focus_ticket_from_kanban(&ticket.id, window, cx);
            } else {
                self.focus_ticket_by_id(&ticket.id, window, cx);
            }
            return;
        }
        self.dismiss_transient_overlays();
        self.tickets
            .open_dispatch_launcher(ticket, self.runtime.controller());
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Closes the Dispatch launcher and invalidates any in-flight worktree launch task.
    pub(crate) fn cancel_ticket_dispatch(&mut self, cx: &mut Context<Self>) {
        self.tickets.cancel_dispatch();
        cx.notify();
    }

    /// Updates the Dispatch launcher's selected Host, re-resolves its checkout root, and recomputes the preview.
    pub(crate) fn select_dispatch_host(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        let is_launching = self
            .tickets
            .dispatch_launcher
            .as_ref()
            .is_some_and(|launcher| launcher.launching);
        if is_launching {
            return;
        }
        let host_kind = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .find(|host| host.id == host_id)
            .map(|host| host.kind.clone());
        let repo_slug = self
            .tickets
            .dispatch_launcher
            .as_ref()
            .map(|launcher| launcher.ticket.repository.clone());
        let resolved_root = repo_slug.as_ref().and_then(|slug| {
            self.tickets
                .resolve_repo_root_for_host(slug, host_kind.as_ref())
        });
        if let Some(launcher) = &mut self.tickets.dispatch_launcher {
            launcher.selected_host_id = host_id;
            launcher.repo_root = resolved_root;
            launcher.error = None;
            launcher.recompute_preview(&self.tickets.config.agents);
            cx.notify();
        }
    }

    /// Updates the Dispatch launcher's selected agent CLI command and recomputes the preview.
    pub(crate) fn select_dispatch_agent(&mut self, agent: String, cx: &mut Context<Self>) {
        if let Some(launcher) = &mut self.tickets.dispatch_launcher {
            if launcher.launching {
                return;
            }
            launcher.selected_agent = agent;
            launcher.error = None;
            launcher.recompute_preview(&self.tickets.config.agents);
            cx.notify();
        }
    }

    /// Triggers a single stale (>60s) Ticket refresh when Tickets is visible, focused, idle, and healthy (paused on errors).
    fn maybe_auto_refresh_stale_tickets(&mut self, cx: &mut Context<Self>) {
        if self.sim_mode {
            return;
        }
        if !self.window_is_active
            || !self.is_tickets_visible()
            || self.tickets.refresh_in_flight
            || !self.tickets.in_flight_repo_fetches.is_empty()
            || self.tickets.status_error.is_some()
            || !self.tickets.has_watched_repos()
            || (self.tickets.effective_filter() == TicketFilter::CurrentRepo
                && self.tickets.current_repo.is_none())
        {
            return;
        }
        let now_ms = self.elapsed_ms();
        if is_ticket_sync_stale(
            self.tickets.effective_last_synced_at_ms(),
            now_ms,
            TICKET_SYNC_STALE_THRESHOLD_MS,
        ) {
            self.refresh_tickets(cx);
        }
    }

    /// Runs a staged progressive discovery + per-repo `TicketSource::list_open` sweep inside the owned `Task<()>`,
    /// merging each repo as it completes and cleanly cancelling remaining queued repos when superseded.
    pub(crate) fn refresh_tickets(&mut self, cx: &mut Context<Self>) {
        if self.sim_mode {
            return;
        }
        self.buddy_picker = None;
        self.tickets.refresh_sweep_generation =
            self.tickets.refresh_sweep_generation.wrapping_add(1);
        let sweep_generation = self.tickets.refresh_sweep_generation;
        let discovery_targets = self.collect_discovery_targets();
        let repo_paths = self.tickets.config.repo_paths.clone();
        let initial_watched = self.tickets.watched_repos();
        self.tickets.refreshing_repos.clear();
        self.tickets.status_error = None;

        if discovery_targets.is_empty() && initial_watched.is_empty() {
            self.tickets.refresh_task = None;
            self.tickets.refresh_in_flight = false;
            let active_key = self.active_session_lookup_key();
            self.tickets.update_loading_flag(active_key.as_ref());
            self.reschedule_deadline_timer(cx);
            cx.notify();
            return;
        }

        let mut repo_generations: HashMap<RepoSlug, u64> =
            HashMap::with_capacity(initial_watched.len());
        for repo in &initial_watched {
            self.tickets.refreshing_repos.insert(repo.clone());
            let generation = self.tickets.bump_repo_fetch_generation(repo);
            repo_generations.insert(repo.clone(), generation);
        }
        let source = self.tickets.source.clone();

        self.tickets.refresh_in_flight = true;
        self.tickets.sync_phase = if !discovery_targets.is_empty() {
            TicketSyncPhase::DiscoveringRepos {
                target_count: discovery_targets.len(),
            }
        } else {
            TicketSyncPhase::SyncingRepos {
                completed: 0,
                total: initial_watched.len(),
                current_repo: initial_watched.first().cloned(),
            }
        };
        let active_key = self.active_session_lookup_key();
        self.tickets.update_loading_flag(active_key.as_ref());
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            let discovery_result = if discovery_targets.is_empty() {
                (BTreeMap::new(), BTreeSet::new(), Vec::new())
            } else {
                spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                    let mut newly_discovered_local_paths: BTreeMap<RepoSlug, String> =
                        BTreeMap::new();
                    let mut newly_discovered_repos: BTreeSet<RepoSlug> = BTreeSet::new();
                    let mut dir_cache_updates: Vec<((HostId, String), Option<RepoSlug>)> =
                        Vec::new();
                    let mut failed_remote_hosts: HashSet<HostId> = HashSet::new();

                    for target in discovery_targets {
                        if matches!(target.host_kind, HostKind::RemoteSsh { .. })
                            && failed_remote_hosts.contains(&target.host_id)
                        {
                            continue;
                        }
                        match probe_repo_for_target(&target, &repo_paths) {
                            Ok(Some((slug, maybe_local_root))) => {
                                if let Some(root) = maybe_local_root {
                                    newly_discovered_local_paths
                                        .entry(slug.clone())
                                        .or_insert(root);
                                }
                                newly_discovered_repos.insert(slug.clone());
                                dir_cache_updates
                                    .push(((target.host_id, target.normalized_dir), Some(slug)));
                            }
                            Ok(None) => {
                                dir_cache_updates
                                    .push(((target.host_id, target.normalized_dir), None));
                            }
                            Err(err) => {
                                eprintln!(
                                    "owo-mux remote repo probe ({}:{}) failed: {err}",
                                    target.host_id, target.normalized_dir
                                );
                                failed_remote_hosts.insert(target.host_id);
                            }
                        }
                    }

                    (
                        newly_discovered_local_paths,
                        newly_discovered_repos,
                        dir_cache_updates,
                    )
                })
                .await
            };

            let stage_two_plan = this.update(cx, |shell, cx| {
                if shell.tickets.refresh_sweep_generation != sweep_generation {
                    return None;
                }
                let (newly_discovered_local_paths, newly_discovered_repos, dir_cache_updates) =
                    discovery_result;
                for (slug, root) in newly_discovered_local_paths {
                    shell
                        .tickets
                        .local_discovered_repo_paths
                        .entry(slug)
                        .or_insert(root);
                }
                shell
                    .tickets
                    .discovered_repos
                    .extend(newly_discovered_repos);
                for (key, slug) in dir_cache_updates {
                    shell.tickets.dir_repo_cache.insert(key, slug);
                }

                let watched_repos = shell.tickets.watched_repos();
                for repo in &watched_repos {
                    shell.tickets.refreshing_repos.insert(repo.clone());
                    repo_generations
                        .entry(repo.clone())
                        .or_insert_with(|| shell.tickets.bump_repo_fetch_generation(repo));
                }

                if !watched_repos.is_empty() {
                    shell.tickets.sync_phase = TicketSyncPhase::SyncingRepos {
                        completed: 0,
                        total: watched_repos.len(),
                        current_repo: watched_repos.first().cloned(),
                    };
                    shell.sync_active_session_repo_inner(false, false, cx);
                    let active_key = shell.active_session_lookup_key();
                    shell.tickets.update_loading_flag(active_key.as_ref());
                    shell.reschedule_deadline_timer_if_sooner(cx);
                    cx.notify();
                }
                Some((watched_repos, repo_generations))
            });

            let Ok(Some((watched_repos, repo_generations))) = stage_two_plan else {
                return;
            };

            let total_repos = watched_repos.len();
            let mut errors = Vec::new();
            for (index, repo) in watched_repos.iter().enumerate() {
                let fetch_source = source.clone();
                let fetch_repo = repo.clone();
                let repo_result = spawn_future_on_qos_queue(ThreadQosClass::Utility, async move {
                    fetch_source.list_open(&fetch_repo).await
                })
                .await;

                let next_repo = watched_repos.get(index + 1).cloned();
                let expected_gen = repo_generations.get(repo).copied();
                let should_continue = this.update(cx, |shell, cx| {
                    if shell.tickets.refresh_sweep_generation != sweep_generation {
                        return false;
                    }
                    let is_stale = expected_gen.is_some_and(|expected| {
                        shell.tickets.repo_fetch_generations.get(repo).copied() != Some(expected)
                    });
                    match repo_result {
                        Ok(open_tickets) => {
                            if !is_stale {
                                let now_ms = shell.elapsed_ms();
                                if shell.notify_completed_tickets_for_repo(
                                    repo,
                                    &open_tickets,
                                    now_ms,
                                ) {
                                    shell.reschedule_deadline_timer_if_sooner(cx);
                                }
                                shell.tickets.record_repo_synced(repo, now_ms);
                                merge_repo_ticket_records(
                                    &mut shell.tickets.records,
                                    repo,
                                    open_tickets,
                                );
                                shell.sync_tickets_to_controller();
                            }
                            shell.tickets.refreshing_repos.remove(repo);
                        }
                        Err(err) => {
                            if !is_stale {
                                errors.push(err.to_string());
                            }
                        }
                    }
                    if let Some(upcoming_repo) = next_repo {
                        shell.tickets.sync_phase = TicketSyncPhase::SyncingRepos {
                            completed: index + 1,
                            total: total_repos,
                            current_repo: Some(upcoming_repo),
                        };
                    }
                    cx.notify();
                    true
                });
                if !matches!(should_continue, Ok(true)) {
                    return;
                }
            }

            let combined_error = if errors.is_empty() {
                None
            } else {
                Some(errors.join(" | "))
            };
            let _ = this.update(cx, |shell, cx| {
                if shell.tickets.refresh_sweep_generation != sweep_generation {
                    return;
                }
                shell.tickets.refresh_in_flight = false;
                shell.tickets.refreshing_repos.clear();
                shell.tickets.status_error = combined_error;
                // Do not auto-retry repos/probes immediately after a refresh pass (prevents retry storms on failure).
                shell.sync_active_session_repo_inner(false, false, cx);
                shell.sync_tickets_to_controller();
                let active_key = shell.active_session_lookup_key();
                shell.tickets.update_loading_flag(active_key.as_ref());
                shell.reschedule_deadline_timer(cx);
                cx.notify();
            });
        });

        self.tickets.refresh_task = Some(task);
    }

    /// Starts background worktree creation for the open Dispatch launcher, then spawns, links, and claims the Session on completion.
    pub(crate) fn confirm_ticket_dispatch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(launcher) = self.tickets.dispatch_launcher.as_mut() else {
            return;
        };
        if launcher.launching {
            return;
        }
        let plan = match &launcher.cached_preview {
            Ok(plan) => plan.clone(),
            Err(_) => return,
        };
        if self
            .runtime
            .controller()
            .linked_sessions_by_ticket()
            .contains_key(&plan.ticket_id)
        {
            let ticket_id = plan.ticket_id.clone();
            self.tickets.cancel_dispatch();
            if self.kanban_modal.is_interactive() {
                self.focus_ticket_from_kanban(&ticket_id, window, cx);
            } else {
                self.focus_ticket_by_id(&ticket_id, window, cx);
            }
            return;
        }
        let Some(host) = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .find(|candidate| candidate.id == plan.host_id)
            .cloned()
        else {
            launcher.error = Some(format!("Unknown Host `{}`", plan.host_id));
            cx.notify();
            return;
        };

        if self.in_flight_dispatches.contains(&plan.ticket_id) {
            launcher.error = Some(format!(
                "Ticket {} already has a dispatch in progress",
                plan.ticket_id
            ));
            cx.notify();
            return;
        }
        launcher.launching = true;
        launcher.error = None;
        self.in_flight_dispatches.insert(plan.ticket_id.clone());
        let tracked_ticket_id = plan.ticket_id.clone();
        self.tickets.dispatch_generation = self.tickets.dispatch_generation.wrapping_add(1);
        let dispatch_generation = self.tickets.dispatch_generation;
        self.focus_handle.focus(window);
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            let background_plan = plan.clone();
            let background_host = host.clone();
            let worktree_result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                prepare_worktree_for_host(&background_plan, &background_host)
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                shell.in_flight_dispatches.remove(&tracked_ticket_id);
                if shell.tickets.dispatch_generation != dispatch_generation {
                    return;
                }
                match worktree_result {
                    Ok(_) => {
                        if let Err(err) = shell.finish_dispatched_session(&plan, &host, cx)
                            && let Some(active_launcher) = &mut shell.tickets.dispatch_launcher
                            && active_launcher.ticket.id == plan.ticket_id
                        {
                            active_launcher.launching = false;
                            active_launcher.error = Some(err.to_string());
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        if let Some(active_launcher) = &mut shell.tickets.dispatch_launcher
                            && active_launcher.ticket.id == plan.ticket_id
                        {
                            active_launcher.launching = false;
                            active_launcher.error = Some(err.to_string());
                        }
                        cx.notify();
                    }
                }
            });
        });

        self.tickets.dispatch_task = Some(task);
    }

    /// Collects deduplicated `(HostId, normalized_dir)` targets from the local process cwd and all open Sessions for background repo discovery.
    fn collect_discovery_targets(&self) -> Vec<RepoDiscoveryTarget> {
        let controller = self.runtime.controller();
        let mut seen: HashSet<(HostId, String)> = HashSet::new();
        let mut targets = Vec::new();
        let local_host_id = self.runtime.local_host_id().clone();

        if let Ok(cwd) = std::env::current_dir()
            && let Some(cwd_str) = cwd.to_str()
            && let Some(normalized_dir) = decode_working_directory_path(cwd_str)
            && seen.insert((local_host_id.clone(), normalized_dir.clone()))
        {
            targets.push(RepoDiscoveryTarget {
                host_id: local_host_id,
                host_kind: HostKind::Local,
                remote_config: None,
                normalized_dir,
            });
        }

        for session in controller.sessions() {
            let Some(host) = controller
                .hosts()
                .iter()
                .find(|candidate| candidate.id == session.host_id)
            else {
                continue;
            };
            let Some(raw_dir) = session.working_directory.as_deref() else {
                continue;
            };
            let Some(normalized_dir) = decode_working_directory_path(raw_dir) else {
                continue;
            };
            if !seen.insert((host.id.clone(), normalized_dir.clone())) {
                continue;
            }
            targets.push(RepoDiscoveryTarget {
                host_id: host.id.clone(),
                host_kind: host.kind.clone(),
                remote_config: self.remote_host_configs.get(&host.id).cloned(),
                normalized_dir,
            });
        }
        targets
    }

    /// Returns the `(HostId, normalized_dir)` cache key for the currently active Session, if it has a valid working directory.
    fn active_session_lookup_key(&self) -> Option<(HostId, String)> {
        let controller = self.runtime.controller();
        let active_id = controller.active_session_id()?;
        let session = controller.session(active_id)?;
        let normalized_dir = session
            .working_directory
            .as_deref()
            .and_then(decode_working_directory_path)?;
        Some((session.host_id.clone(), normalized_dir))
    }

    /// Captures the active Session's `(SessionId, HostId, normalized_dir)` tuple for cwd change detection.
    fn active_session_cwd_snapshot(&self) -> Option<(SessionId, HostId, Option<String>)> {
        let controller = self.runtime.controller();
        let active_id = controller.active_session_id()?;
        let session = controller.session(active_id)?;
        let normalized_dir = session
            .working_directory
            .as_deref()
            .and_then(decode_working_directory_path);
        Some((active_id, session.host_id.clone(), normalized_dir))
    }

    /// Re-runs `sync_active_session_repo` only when the active Session or its working directory has changed; returns `true` if synced.
    fn sync_active_session_repo_if_cwd_changed(&mut self, cx: &mut Context<Self>) -> bool {
        // Fast borrowed comparison avoids per-tick heap allocations during burst polling.
        let controller = self.runtime.controller();
        let active_borrowed = controller
            .active_session_id()
            .and_then(|active_id| controller.session(active_id))
            .map(|session| {
                (
                    session.id,
                    &session.host_id,
                    session.working_directory.as_deref(),
                )
            });
        let unchanged = match (&self.last_active_session_cwd, active_borrowed) {
            (None, None) => true,
            (Some((last_id, last_host, last_dir)), Some((cur_id, cur_host, cur_dir))) => {
                *last_id == cur_id && last_host == cur_host && last_dir.as_deref() == cur_dir
            }
            _ => false,
        };
        if unchanged {
            return false;
        }
        self.sync_active_session_repo(cx);
        true
    }

    /// Forces an immediate backend cwd refresh for the active Session before syncing its repository and auto-fetching tickets.
    fn refresh_active_session_cwd_and_repo(
        &mut self,
        check_stale_current_repo: bool,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = self.runtime.refresh_active_session_working_directory() {
            self.last_error = Some(err.to_string());
        }
        self.check_sessions_cwd_dirty(self.elapsed_ms());
        self.sync_active_session_repo_inner(true, check_stale_current_repo, cx);
        self.reschedule_deadline_timer(cx);
    }

    /// Resolves the active Session's repository, launching background git/SSH discovery or ticket auto-fetch when needed.
    fn sync_active_session_repo(&mut self, cx: &mut Context<Self>) {
        self.sync_active_session_repo_inner(true, false, cx);
    }

    /// Resolves `current_repo` from `[repos]` and `dir_repo_cache`, optionally triggering background discovery/auto-fetch when `allow_background_io` is `true`.
    fn sync_active_session_repo_inner(
        &mut self,
        allow_background_io: bool,
        check_stale_current_repo: bool,
        cx: &mut Context<Self>,
    ) {
        self.last_active_session_cwd = self.active_session_cwd_snapshot();
        if self.sim_mode {
            return;
        }
        self.sync_status_bar_usage_poll_task(cx);
        let local_host_id = self.runtime.local_host_id().clone();
        let fallback_process_cwd = std::env::current_dir()
            .ok()
            .and_then(|cwd| cwd.to_str().map(ToString::to_string));

        let resolution = resolve_active_session_repo(
            self.runtime.controller(),
            &self.tickets.config.repo_paths,
            &self.tickets.dir_repo_cache,
            &local_host_id,
            fallback_process_cwd.as_deref(),
        );

        let previous_current_repo = self.tickets.current_repo.clone();
        let previous_syncing = self.tickets.sync_phase.is_syncing();
        match resolution {
            ActiveRepoResolution::Resolved(Some(repo)) => {
                let repo_changed = previous_current_repo.as_ref() != Some(&repo);
                self.tickets.discovered_repos.insert(repo.clone());
                self.tickets.current_repo = Some(repo.clone());
                self.tickets.rebuild_grouped(self.runtime.controller());
                let in_flight = self.tickets.in_flight_repo_fetches.contains(&repo)
                    || (self.tickets.refresh_in_flight
                        && self.tickets.refreshing_repos.contains(&repo));
                let unfetched = !self.tickets.fetched_repos.contains(&repo);
                let stale_current_repo = self.tickets.filter == TicketFilter::CurrentRepo
                    && self.window_is_active
                    && self.is_tickets_visible()
                    && self.tickets.status_error.is_none()
                    && (repo_changed || check_stale_current_repo)
                    && is_ticket_sync_stale(
                        self.tickets.repo_last_synced_ms.get(&repo).copied(),
                        self.elapsed_ms(),
                        TICKET_SYNC_STALE_THRESHOLD_MS,
                    );
                if allow_background_io && !in_flight && (unfetched || stale_current_repo) {
                    self.fetch_tickets_for_repo(repo, cx);
                }
            }
            ActiveRepoResolution::Resolved(None) => {
                self.tickets.current_repo = None;
                self.tickets.rebuild_grouped(self.runtime.controller());
            }
            ActiveRepoResolution::NeedsBackgroundLookup {
                host_id,
                normalized_dir,
            } => {
                self.tickets.current_repo = None;
                self.tickets.rebuild_grouped(self.runtime.controller());
                if allow_background_io {
                    self.spawn_background_repo_lookup(host_id, normalized_dir, cx);
                }
            }
        }
        let active_key = self.active_session_lookup_key();
        self.tickets.update_loading_flag(active_key.as_ref());
        if self.tickets.current_repo != previous_current_repo
            || self.tickets.sync_phase.is_syncing() != previous_syncing
        {
            self.reschedule_deadline_timer(cx);
        }
    }

    /// Spawns a deduplicated background git/SSH probe for `(host_id, normalized_dir)`, caching `Ok(Some/None)` without caching transport errors.
    fn spawn_background_repo_lookup(
        &mut self,
        host_id: HostId,
        normalized_dir: String,
        cx: &mut Context<Self>,
    ) {
        // Validate host existence BEFORE recording in-flight state (PROG-064, RULE-025).
        let Some(host_kind) = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .find(|host| host.id == host_id)
            .map(|host| host.kind.clone())
        else {
            return;
        };
        let cache_key = (host_id.clone(), normalized_dir.clone());
        if !self.tickets.in_flight_dir_lookups.insert(cache_key.clone()) {
            return;
        }
        let target = RepoDiscoveryTarget {
            host_id: host_id.clone(),
            host_kind,
            remote_config: self.remote_host_configs.get(&host_id).cloned(),
            normalized_dir,
        };
        let repo_paths = self.tickets.config.repo_paths.clone();

        cx.spawn(async move |this, cx| {
            let lookup_result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                probe_repo_for_target(&target, &repo_paths)
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                shell.tickets.in_flight_dir_lookups.remove(&cache_key);
                let still_active = shell.active_session_lookup_key().as_ref() == Some(&cache_key);
                match lookup_result {
                    Ok(Some((slug, maybe_local_root))) => {
                        if let Some(root) = maybe_local_root {
                            shell
                                .tickets
                                .local_discovered_repo_paths
                                .entry(slug.clone())
                                .or_insert(root);
                        }
                        shell.tickets.discovered_repos.insert(slug.clone());
                        shell.tickets.dir_repo_cache.insert(cache_key, Some(slug));
                        if still_active {
                            shell.sync_active_session_repo(cx);
                        }
                    }
                    Ok(None) => {
                        shell.tickets.dir_repo_cache.insert(cache_key, None);
                        if still_active {
                            shell.sync_active_session_repo(cx);
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "owo-mux background repo lookup ({}:{}) failed: {err}",
                            cache_key.0, cache_key.1
                        );
                    }
                }
                let active_key = shell.active_session_lookup_key();
                shell.tickets.update_loading_flag(active_key.as_ref());
                shell.reschedule_deadline_timer(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Fetches open Tickets for a single `repo` in the background, guarded by per-repo fetch generations against stale overwrites.
    fn fetch_tickets_for_repo(&mut self, repo: RepoSlug, cx: &mut Context<Self>) {
        if !self.tickets.in_flight_repo_fetches.insert(repo.clone()) {
            return;
        }
        let generation = self.tickets.bump_repo_fetch_generation(&repo);
        let active_key = self.active_session_lookup_key();
        self.tickets.update_loading_flag(active_key.as_ref());
        self.reschedule_deadline_timer_if_sooner(cx);
        let source = self.tickets.source.clone();

        cx.spawn(async move |this, cx| {
            let fetch_repo = repo.clone();
            let result = spawn_future_on_qos_queue(ThreadQosClass::Utility, async move {
                source.list_open(&fetch_repo).await
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                shell.tickets.in_flight_repo_fetches.remove(&repo);
                let is_current_generation =
                    shell.tickets.repo_fetch_generations.get(&repo).copied() == Some(generation);
                let is_active_repo = shell.tickets.current_repo.as_ref() == Some(&repo);
                match result {
                    Ok(open_tickets) => {
                        if is_current_generation {
                            let now_ms = shell.elapsed_ms();
                            shell.notify_completed_tickets_for_repo(&repo, &open_tickets, now_ms);
                            shell.tickets.record_repo_synced(&repo, now_ms);
                            shell.tickets.discovered_repos.insert(repo.clone());
                            merge_repo_ticket_records(
                                &mut shell.tickets.records,
                                &repo,
                                open_tickets,
                            );
                            if is_active_repo && !shell.tickets.refresh_in_flight {
                                shell.tickets.status_error = None;
                            }
                            shell.sync_tickets_to_controller();
                        }
                    }
                    Err(err) => {
                        if is_current_generation
                            && is_active_repo
                            && !shell.tickets.refresh_in_flight
                        {
                            shell.tickets.status_error = Some(err.to_string());
                        }
                    }
                }
                let active_key = shell.active_session_lookup_key();
                shell.tickets.update_loading_flag(active_key.as_ref());
                shell.reschedule_deadline_timer(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Projects all fetched `TicketRecord`s into `CockpitRuntime` domain tickets and rebuilds the panel's cached sections.
    fn sync_tickets_to_controller(&mut self) {
        let linked = self.runtime.controller().linked_sessions_by_ticket();
        let all_grouped = group_tickets(
            &self.tickets.records,
            &linked,
            TicketFilter::AllWatchedRepos,
            None,
        );
        let domain_tickets = all_grouped
            .frontier
            .iter()
            .chain(all_grouped.active.iter())
            .chain(all_grouped.blocked.iter())
            .map(|ticket| {
                ticket
                    .record
                    .to_domain_ticket(ticket.state, ticket.linked_session_id)
            })
            .collect();
        self.runtime.sync_tickets(domain_tickets);
        self.tickets.rebuild_grouped(self.runtime.controller());
    }

    /// Toggles the unprivileged macOS Keep Alive IOKit assertion via headless MCP/CLI control, dismissing Sidebar menus only on success (`RULE-027`, `PROG-064`).
    fn apply_keep_alive_toggle(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<JsonValue, ControlError> {
        let next = !self.keep_alive.is_enabled();
        self.set_keep_alive_enabled(next, cx)?;
        self.sidebar_rename = None;
        self.sidebar_context_menu = None;
        self.buddy_picker = None;
        let controller = self.runtime.controller();
        let summary = self
            .keep_alive
            .summary(controller.hosts(), controller.sessions());
        Ok(serialize_keep_alive_payload(
            &summary,
            false,
            self.keep_alive_error.as_deref(),
        ))
    }

    /// Dispatches macOS IOKit/CoreGraphics power and display probes on a `QOS_CLASS_UTILITY` background task off the GPUI main thread.
    ///
    /// Triggered on Keep Alive enable and by event-driven `MacOsPowerEnvironmentObserver` wakeups
    /// (falling back to `POWER_ENV_FALLBACK_POLL_INTERVAL_MS` only if OS registration failed).
    fn trigger_keep_alive_environment_probe(&mut self, cx: &mut Context<Self>) {
        if self.sim_mode {
            return;
        }
        if self.power_env_observer.is_none() && self.keep_alive.is_enabled() {
            let now_ms = self.elapsed_ms();
            self.power_probe_fallback_next_ms =
                Some(now_ms.saturating_add(POWER_ENV_FALLBACK_POLL_INTERVAL_MS));
        }
        if self.power_probe_in_flight {
            self.power_probe_requeue = true;
            return;
        }
        self.power_probe_in_flight = true;
        self.power_probe_requeue = false;
        cx.spawn(async move |this, cx| {
            let outcome =
                spawn_on_qos_queue(ThreadQosClass::Utility, probe_macos_power_environment).await;
            let _ = this.update(cx, |shell, cx| {
                shell.power_probe_in_flight = false;
                let changed = match outcome {
                    Ok(env) => {
                        let cleared_error = shell.keep_alive_error.take().is_some();
                        shell.keep_alive.apply_probed_environment(env) || cleared_error
                    }
                    Err(err) => {
                        if !shell.keep_alive.is_enabled() {
                            false
                        } else {
                            let next_error = Some(err.to_string());
                            let changed = shell.keep_alive_error != next_error;
                            shell.keep_alive_error = next_error;
                            changed
                        }
                    }
                };
                if changed {
                    let mask = route_panel_dirty_mask(FrameDirtyInputs {
                        status_bar_changed: true,
                        system_monitor_visible: shell.system_monitor.is_some(),
                        ..Default::default()
                    });
                    shell.notify_panels(mask, cx);
                }
                if std::mem::replace(&mut shell.power_probe_requeue, false)
                    && shell.keep_alive.is_enabled()
                {
                    shell.trigger_keep_alive_environment_probe(cx);
                }
            });
        })
        .detach();
    }

    /// Toggles the `Artifacts` tab inside the unified right drawer (`Cmd+Shift+A`).
    pub(crate) fn toggle_artifact_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_context_override = None;
        match self.runtime.toggle_panel(PanelSlot::Artifact) {
            Ok(visible) => {
                self.sync_right_drawer_side_effects(cx);
                if !visible {
                    self.focus_handle.focus(window);
                }
                self.last_error = None;
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// Reloads the headless MCP Artifact host, surfacing any reload error in the panel banner.
    pub(crate) fn reload_artifact_panel(&mut self, cx: &mut Context<Self>) {
        self.buddy_picker = None;
        if let Err(err) = self.artifact_panel.reload() {
            self.artifact_panel.set_error(err.to_string());
        }
        cx.notify();
    }

    /// Explicitly tears down any headless MCP `ArtifactPanelHost` state and loopback server.
    pub(crate) fn close_artifact_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.buddy_picker = None;
        self.dismiss_artifact_hover_preview_internal();
        self.artifact_panel.close();
        self.remote_artifact_fetch.invalidate();
        self.sync_artifact_hot_reload_task(cx);
        self.active_wasm_panel_id = None;
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Returns `true` when the active Artifacts tab is visible, the main window is focused, and no modal or Buddy picker occludes previews (`RULE-027`).
    fn can_show_artifact_hover_preview(&self) -> bool {
        should_allow_artifact_hover_preview(
            self.window_is_active,
            self.has_open_modal_overlay(),
            self.buddy_picker.is_some(),
            self.runtime
                .controller()
                .is_panel_visible(PanelSlot::Artifact),
        )
    }

    /// Immediately clears hover preview state, cancels pending timers/snapshots, and stops the preview loopback server (`RULE-025`).
    fn dismiss_artifact_hover_preview_internal(&mut self) -> bool {
        let had_state = self.artifact_hover_preview.dismiss();
        let had_timer = self.artifact_preview_timer_task.take().is_some();
        let had_snapshot_task = self.artifact_preview_snapshot_task.take().is_some();
        self.artifact_snapshotter.cancel();
        let had_host = self.artifact_preview_host.active_url().is_some()
            || self.artifact_preview_host.error_message().is_some();
        self.artifact_preview_host.set_visible(false);
        self.artifact_preview_host.close();
        had_state || had_timer || had_snapshot_task || had_host
    }

    /// Starts or resets the debounced hover preview timer when the pointer enters an Artifacts list row (`#236`).
    pub(crate) fn handle_artifact_row_hover_enter(
        &mut self,
        item: DiscoveredArtifact,
        cx: &mut Context<Self>,
    ) {
        if !self.can_show_artifact_hover_preview() {
            return;
        }
        let Some(generation) = self.artifact_hover_preview.begin_hover(item) else {
            return;
        };
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(PREVIEW_HOVER_DEBOUNCE_MS))
                .await;
            let _ = this.update(cx, |shell, cx| {
                if !shell.can_show_artifact_hover_preview() {
                    if shell.dismiss_artifact_hover_preview_internal() {
                        shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                    }
                    return;
                }
                let Some(hovered_item) = shell
                    .artifact_hover_preview
                    .activate_debounced_hover(generation)
                else {
                    return;
                };
                shell.activate_debounced_artifact_preview(hovered_item, cx);
            });
        });
        self.artifact_preview_timer_task = Some(task);
    }

    /// Handles pointer leave on an Artifacts row, ignoring stale leaves after moving onto another row and applying a short leave grace to avoid row-gap flicker (`#236`).
    pub(crate) fn handle_artifact_row_hover_leave(
        &mut self,
        key: ArtifactPreviewKey,
        cx: &mut Context<Self>,
    ) {
        match self.artifact_hover_preview.clear_hover_if_matches(&key) {
            HoverLeaveOutcome::Ignored => {}
            HoverLeaveOutcome::DismissedImmediately => {
                self.artifact_preview_timer_task = None;
            }
            HoverLeaveOutcome::ScheduleGrace { generation } => {
                let task = cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(PREVIEW_HOVER_LEAVE_GRACE_MS))
                        .await;
                    let _ = this.update(cx, |shell, cx| {
                        if shell.artifact_hover_preview.finish_leave_grace(generation) {
                            shell.artifact_preview_timer_task = None;
                            shell.artifact_preview_snapshot_task = None;
                            shell.artifact_snapshotter.cancel();
                            shell.artifact_preview_host.set_visible(false);
                            shell.artifact_preview_host.close();
                            shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                        }
                    });
                });
                self.artifact_preview_timer_task = Some(task);
            }
        }
    }

    /// Resolves a validated `ResolvedArtifact` from the bounded desktop thumbnail cache (`0 ms`) or kicks off an offscreen `1440×900` `WKWebView` snapshot (`RULE-027`, `#252`).
    fn load_resolved_artifact_preview(
        &mut self,
        key: ArtifactPreviewKey,
        title: String,
        resolved: ResolvedArtifact,
        existing_fetch_generation: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let cache_key = ArtifactSnapshotCacheKey::from_resolved(&resolved, None);
        if let Some(cached_image) = self.artifact_snapshot_cache.get(&cache_key) {
            self.artifact_preview_snapshot_task = None;
            self.artifact_snapshotter.cancel();
            self.artifact_preview_host.close();
            if let Some(fetch_gen) = existing_fetch_generation {
                let _ = self
                    .artifact_hover_preview
                    .complete_preview_ready(fetch_gen, &key, cached_image);
            } else {
                self.artifact_hover_preview
                    .set_preview_ready(key, title, cached_image);
            }
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            return;
        }

        if let Err(err) = self.artifact_preview_host.open_artifact(resolved) {
            self.artifact_preview_snapshot_task = None;
            self.artifact_snapshotter.cancel();
            self.artifact_preview_host.close();
            if let Some(fetch_gen) = existing_fetch_generation {
                let _ = self.artifact_hover_preview.complete_preview_error(
                    fetch_gen,
                    &key,
                    err.to_string(),
                );
            } else {
                self.artifact_hover_preview
                    .set_preview_error(key, title, err.to_string());
            }
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            return;
        }

        let Some(target_url) = self.artifact_preview_host.active_url().map(str::to_owned) else {
            self.artifact_preview_snapshot_task = None;
            self.artifact_snapshotter.cancel();
            self.artifact_preview_host.close();
            let message = "preview target URL unavailable".to_string();
            if let Some(fetch_gen) = existing_fetch_generation {
                let _ = self
                    .artifact_hover_preview
                    .complete_preview_error(fetch_gen, &key, message);
            } else {
                self.artifact_hover_preview
                    .set_preview_error(key, title, message);
            }
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            return;
        };

        let fetch_generation = match existing_fetch_generation {
            Some(gen_id) => gen_id,
            None => self
                .artifact_hover_preview
                .set_preview_loading(key.clone(), title.clone()),
        };
        self.start_artifact_preview_snapshot(
            fetch_generation,
            key,
            target_url,
            cache_key,
            cx,
        );
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
    }

    /// Launches an offscreen `1440×900` `WKWebView` snapshot for `target_url` and bridges its main-thread callback via `wakeup_channel()` (`#252`).
    fn start_artifact_preview_snapshot(
        &mut self,
        fetch_generation: u64,
        key: ArtifactPreviewKey,
        target_url: String,
        cache_key: ArtifactSnapshotCacheKey,
        cx: &mut Context<Self>,
    ) {
        self.artifact_preview_snapshot_task = None;
        let result_slot: Arc<Mutex<Option<Result<CapturedArtifactSnapshot, CoreError>>>> =
            Arc::new(Mutex::new(None));
        let (wakeup_signal, wakeup_rx) = wakeup_channel();
        let slot_for_callback = Arc::clone(&result_slot);

        if let Err(err) = self.artifact_snapshotter.capture_url(&target_url, move |res| {
            match slot_for_callback.lock() {
                Ok(mut guard) => *guard = Some(res),
                Err(poisoned) => *poisoned.into_inner() = Some(res),
            }
            wakeup_signal.signal();
        }) {
            self.artifact_preview_host.close();
            let _ = self.artifact_hover_preview.complete_preview_error(
                fetch_generation,
                &key,
                err.to_string(),
            );
            return;
        }

        let task = cx.spawn(async move |this, cx| {
            wakeup_rx.wait().await;
            let outcome = match result_slot.lock() {
                Ok(mut guard) => guard.take(),
                Err(poisoned) => poisoned.into_inner().take(),
            };
            let Some(outcome) = outcome else {
                return;
            };
            let _ = this.update(cx, |shell, cx| {
                if !shell.can_show_artifact_hover_preview() {
                    return;
                }
                if !shell
                    .artifact_hover_preview
                    .is_current_fetch(fetch_generation, &key)
                {
                    return;
                }
                shell.artifact_preview_snapshot_task = None;
                shell.artifact_preview_host.close();
                match outcome {
                    Ok(captured) => {
                        let image = Arc::clone(&captured.image);
                        shell
                            .artifact_snapshot_cache
                            .insert(cache_key, captured.image);
                        if shell
                            .artifact_hover_preview
                            .complete_preview_ready(fetch_generation, &key, image)
                        {
                            shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                        }
                    }
                    Err(err) => {
                        if shell.artifact_hover_preview.complete_preview_error(
                            fetch_generation,
                            &key,
                            err.to_string(),
                        ) {
                            shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                        }
                    }
                }
            });
        });
        self.artifact_preview_snapshot_task = Some(task);
    }

    /// Builds a normalized `(RemoteArtifactRequest, Option<fallback_host>)` for remote `DiscoveredArtifact` entries (`RULE-027`).
    fn remote_request_for_discovered_artifact(
        &self,
        item: &DiscoveredArtifact,
    ) -> Option<(RemoteArtifactRequest, Option<String>)> {
        match &item.target {
            DiscoveredArtifactTarget::RemotePull { host } => {
                let explicit_title = item
                    .is_explicit_artifact_block()
                    .then(|| item.title.clone());
                let local_host_id = self.runtime.local_host_id();
                let fallback_host = self
                    .runtime
                    .controller()
                    .session(item.session_id)
                    .map(|session| &session.host_id)
                    .filter(|host_id| *host_id != local_host_id)
                    .or_else(|| (&item.host_id != local_host_id).then_some(&item.host_id))
                    .map(|host_id| host_id.as_str().to_string());
                Some((
                    RemoteArtifactRequest::ArtifactPull {
                        host: host.clone(),
                        title: explicit_title,
                    },
                    fallback_host,
                ))
            }
            DiscoveredArtifactTarget::FilePath(path) if item.is_remote_file => {
                let cwd = self
                    .runtime
                    .controller()
                    .session(item.session_id)
                    .and_then(|session| session.working_directory.as_deref());
                let resolved_path = resolve_relative_artifact_path(path, cwd);
                Some((
                    RemoteArtifactRequest::RemoteFile {
                        host: item.host_id.as_str().to_string(),
                        remote_path: resolved_path,
                    },
                    None,
                ))
            }
            DiscoveredArtifactTarget::FilePath(_) | DiscoveredArtifactTarget::Url(_) => None,
        }
    }

    /// Returns the shared process-scoped `0o700` remote artifact cache, initializing it lazily on first use (`RULE-027`).
    fn ensure_remote_artifact_cache(
        &mut self,
    ) -> Result<Arc<RemoteArtifactCache>, RemoteArtifactError> {
        match &self.remote_artifact_cache {
            Some(existing) => Ok(Arc::clone(existing)),
            None => {
                let shared = Arc::new(RemoteArtifactCache::new()?);
                self.remote_artifact_cache = Some(Arc::clone(&shared));
                Ok(shared)
            }
        }
    }

    /// Evicts any cached hover-preview desktop thumbnail matching a local artifact path (raw, CWD-resolved, and tilde-expanded).
    fn evict_snapshot_for_local_path(&mut self, session_id: SessionId, raw_path: &str) {
        self.artifact_snapshot_cache.evict_target(raw_path);
        let cwd = self
            .runtime
            .controller()
            .session(session_id)
            .and_then(|session| session.working_directory.as_deref());
        let resolved_path = resolve_relative_artifact_path(raw_path, cwd);
        if resolved_path != raw_path {
            self.artifact_snapshot_cache.evict_target(&resolved_path);
        }
        if let Ok(expanded) = expand_tilde_path(&resolved_path) {
            self.artifact_snapshot_cache
                .evict_target(&expanded.to_string_lossy());
        }
    }

    /// Removes a confirmed-missing artifact from `session_id` (archiving it in the bounded missing set),
    /// dismisses any matching hover preview, and evicts stale cached remote/snapshot data without setting an error banner (`#284`).
    ///
    /// When `expected_last_seen_seq` is `Some(seq)`, skips pruning if `session_id` has since recorded a newer sighting for `dedup_key`.
    fn prune_missing_discovered_artifact_without_notify(
        &mut self,
        session_id: SessionId,
        dedup_key: &str,
        expected_last_seen_seq: Option<u64>,
        remote_request: Option<&RemoteArtifactRequest>,
    ) -> bool {
        if let Some(expected_seq) = expected_last_seen_seq
            && let Some(current) = self
                .runtime
                .session_artifacts(session_id)
                .iter()
                .find(|entry| entry.dedup_key == dedup_key)
            && current.last_seen_seq > expected_seq
        {
            return false;
        }

        let removed = self
            .runtime
            .prune_missing_session_artifact(session_id, dedup_key);
        let key = ArtifactPreviewKey {
            session_id,
            dedup_key: dedup_key.to_string(),
        };
        let mut changed = removed.is_some();

        if self.artifact_hover_preview.matches_key(&key) {
            changed |= self.dismiss_artifact_hover_preview_internal();
        }

        let resolved_remote_req = remote_request.cloned().or_else(|| {
            removed.as_ref().and_then(|item| {
                let (req, fallback_host) = self.remote_request_for_discovered_artifact(item)?;
                resolve_remote_artifact_request(
                    &req,
                    fallback_host.as_deref(),
                    &self.remote_host_configs,
                )
                .ok()
                .map(|(_, normalized)| normalized)
            })
        });
        if let Some(req) = resolved_remote_req
            && let Some(evicted) = self.cached_remote_artifacts.remove(&req)
        {
            self.artifact_snapshot_cache
                .evict_target(&evicted.local_path.to_string_lossy());
            if let Some(cache) = &self.remote_artifact_cache {
                cache.remove_fetch_dir(&evicted.fetch_dir);
            }
        }

        if let Some(item) = &removed
            && !item.is_remote_file
            && let DiscoveredArtifactTarget::FilePath(path) = &item.target
        {
            self.evict_snapshot_for_local_path(session_id, path);
        }

        changed
    }

    /// Prunes a confirmed-missing artifact and notifies `PanelDirtyMask::RIGHT_DRAWER` when state changed (`RULE-027`, `#284`).
    fn prune_missing_discovered_artifact(
        &mut self,
        session_id: SessionId,
        dedup_key: &str,
        expected_last_seen_seq: Option<u64>,
        remote_request: Option<&RemoteArtifactRequest>,
        cx: &mut Context<Self>,
    ) {
        if self.prune_missing_discovered_artifact_without_notify(
            session_id,
            dedup_key,
            expected_last_seen_seq,
            remote_request,
        ) {
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        }
    }

    /// Reconciles active Session local and remote artifacts against disk/SSH existence, pruning confirmed missing files and auto-restoring archived files that reappear (`#284`).
    fn reconcile_active_session_artifacts(&mut self, force: bool, cx: &mut Context<Self>) {
        if self.sim_mode {
            return;
        }
        let Some(session_id) = self.runtime.controller().active_session_id() else {
            return;
        };

        let local_outcome = reconcile_local_session_artifacts(&mut self.runtime, session_id);
        let mut local_changed = local_outcome.restored_count > 0;
        for pruned in local_outcome.pruned {
            local_changed = true;
            let key = ArtifactPreviewKey::from_artifact(&pruned);
            if self.artifact_hover_preview.matches_key(&key) {
                self.dismiss_artifact_hover_preview_internal();
            }
            if let DiscoveredArtifactTarget::FilePath(path) = &pruned.target {
                self.evict_snapshot_for_local_path(session_id, path);
            }
        }
        if local_changed {
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        }

        if !force && self.in_flight_artifact_probe_session == Some(session_id) {
            return;
        }

        let mut seen_keys: HashSet<String> = HashSet::new();
        let mut grouped_batches: BTreeMap<HostId, Vec<RemoteArtifactProbeItem>> = BTreeMap::new();
        let candidates: Vec<(DiscoveredArtifact, bool)> = self
            .runtime
            .session_artifacts(session_id)
            .iter()
            .cloned()
            .map(|item| (item, false))
            .chain(
                self.runtime
                    .missing_session_artifacts(session_id)
                    .iter()
                    .cloned()
                    .map(|item| (item, true)),
            )
            .collect();

        for (artifact, is_archived) in candidates {
            if !seen_keys.insert(artifact.dedup_key.clone()) {
                continue;
            }
            let Some((raw_request, fallback_host)) =
                self.remote_request_for_discovered_artifact(&artifact)
            else {
                continue;
            };
            let Ok((host_config, resolved_request)) = resolve_remote_artifact_request(
                &raw_request,
                fallback_host.as_deref(),
                &self.remote_host_configs,
            ) else {
                continue;
            };
            if build_remote_artifact_fetch_command(&resolved_request).is_err() {
                continue;
            }
            grouped_batches
                .entry(host_config.id.clone())
                .or_default()
                .push(RemoteArtifactProbeItem {
                    artifact,
                    is_archived,
                    resolved_request,
                });
        }

        if grouped_batches.is_empty() {
            return;
        }

        self.artifact_probe_generation = self.artifact_probe_generation.saturating_add(1);
        let generation = self.artifact_probe_generation;
        self.in_flight_artifact_probe_session = Some(session_id);
        let remote_host_configs = self.remote_host_configs.clone();

        self.artifact_probe_task = Some(cx.spawn(async move |this, cx| {
            let probe_results = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                let mut resolved_outcomes: Vec<(RemoteArtifactProbeItem, RemoteArtifactExistence)> =
                    Vec::new();
                for (host_id, entries) in grouped_batches {
                    let requests: Vec<RemoteArtifactRequest> = entries
                        .iter()
                        .map(|entry| entry.resolved_request.clone())
                        .collect();
                    let Ok(statuses) = probe_remote_artifacts_existence(
                        host_id.as_str(),
                        &requests,
                        &remote_host_configs,
                    ) else {
                        continue;
                    };
                    for (entry, maybe_status) in entries.into_iter().zip(statuses) {
                        if let Some(status) = maybe_status {
                            resolved_outcomes.push((entry, status));
                        }
                    }
                }
                resolved_outcomes
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                if shell.artifact_probe_generation != generation {
                    return;
                }
                shell.in_flight_artifact_probe_session = None;
                shell.artifact_probe_task = None;
                if shell.runtime.controller().session(session_id).is_none() {
                    return;
                }
                let mut changed = false;
                for (entry, existence) in probe_results {
                    match (entry.is_archived, existence) {
                        (false, RemoteArtifactExistence::Missing) => {
                            changed |= shell.prune_missing_discovered_artifact_without_notify(
                                session_id,
                                &entry.artifact.dedup_key,
                                Some(entry.artifact.last_seen_seq),
                                Some(&entry.resolved_request),
                            );
                        }
                        (true, RemoteArtifactExistence::Exists) => {
                            changed |= shell.runtime.restore_session_artifact(entry.artifact);
                        }
                        (false, RemoteArtifactExistence::Exists)
                        | (true, RemoteArtifactExistence::Missing) => {}
                    }
                }
                if changed {
                    shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                }
            });
        }));
    }

    /// Loads a local file, URL, or remote SSH artifact into the isolated bottom hover preview host after debounce fires (`#236`).
    fn activate_debounced_artifact_preview(
        &mut self,
        item: DiscoveredArtifact,
        cx: &mut Context<Self>,
    ) {
        let key = ArtifactPreviewKey::from_artifact(&item);
        let title = item.title.clone();

        if let Some((request, fallback_host)) = self.remote_request_for_discovered_artifact(&item) {
            self.start_remote_artifact_preview_fetch(
                key,
                item.last_seen_seq,
                title,
                request,
                fallback_host.as_deref(),
                cx,
            );
            return;
        }

        let resolved_result: Result<ResolvedArtifact, ArtifactError> = match &item.target {
            DiscoveredArtifactTarget::Url(url) => ArtifactResolver::resolve_user_input(url),
            DiscoveredArtifactTarget::FilePath(path) => {
                let cwd = self
                    .runtime
                    .controller()
                    .session(item.session_id)
                    .and_then(|session| session.working_directory.as_deref());
                let resolved_path = resolve_relative_artifact_path(path, cwd);
                ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlFile(resolved_path))
            }
            DiscoveredArtifactTarget::RemotePull { .. } => Err(ArtifactError::Io {
                context: "preview remote artifact".into(),
                message: "remote preview request unavailable".into(),
            }),
        };

        match resolved_result {
            Ok(resolved) => {
                self.load_resolved_artifact_preview(key, title, resolved, None, cx);
            }
            Err(ArtifactError::PathNotFound { .. }) => {
                self.prune_missing_discovered_artifact(
                    item.session_id,
                    &item.dedup_key,
                    Some(item.last_seen_seq),
                    None,
                    cx,
                );
            }
            Err(err) => {
                self.artifact_preview_snapshot_task = None;
                self.artifact_snapshotter.cancel();
                self.artifact_preview_host.close();
                self.artifact_hover_preview
                    .set_preview_error(key, title, err.to_string());
                self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            }
        }
    }

    /// Resolves a remote HTML artifact from the session cache immediately or pulls it asynchronously for hover preview without opening the external browser (`#236`, `#252`).
    fn start_remote_artifact_preview_fetch(
        &mut self,
        key: ArtifactPreviewKey,
        expected_last_seen_seq: u64,
        title: String,
        request: RemoteArtifactRequest,
        fallback_host: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let (_host_config, resolved_request) = match resolve_remote_artifact_request(
            &request,
            fallback_host,
            &self.remote_host_configs,
        ) {
            Ok(resolved) => resolved,
            Err(err) => {
                self.artifact_preview_snapshot_task = None;
                self.artifact_snapshotter.cancel();
                self.artifact_preview_host.close();
                self.artifact_hover_preview
                    .set_preview_error(key, title, err.to_string());
                self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                return;
            }
        };

        if let Some(cached) =
            lookup_cached_remote_artifact(&self.cached_remote_artifacts, &resolved_request)
        {
            let resolved = cached.resolved_artifact.clone();
            self.load_resolved_artifact_preview(key, title, resolved, None, cx);
            return;
        }

        if let Err(err) = build_remote_artifact_fetch_command(&resolved_request) {
            self.artifact_preview_snapshot_task = None;
            self.artifact_snapshotter.cancel();
            self.artifact_preview_host.close();
            self.artifact_hover_preview
                .set_preview_error(key, title, err.to_string());
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            return;
        }

        let cache = match self.ensure_remote_artifact_cache() {
            Ok(cache) => cache,
            Err(err) => {
                self.artifact_preview_snapshot_task = None;
                self.artifact_snapshotter.cancel();
                self.artifact_preview_host.close();
                self.artifact_hover_preview
                    .set_preview_error(key, title, err.to_string());
                self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                return;
            }
        };

        self.artifact_preview_snapshot_task = None;
        self.artifact_snapshotter.cancel();
        self.artifact_preview_host.set_visible(false);
        self.artifact_preview_host.close();
        let fetch_generation = self
            .artifact_hover_preview
            .set_preview_loading(key.clone(), title.clone());
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);

        let remote_host_configs = self.remote_host_configs.clone();
        let cache_for_task = Arc::clone(&cache);
        let request_for_cache = resolved_request.clone();

        cx.spawn(async move |this, cx| {
            let fetch_result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                fetch_remote_artifact(&resolved_request, &remote_host_configs, &cache_for_task)
            })
            .await;

            let _ = this.update(cx, |shell, cx| match fetch_result {
                Ok(fetched) => {
                    if shell.remote_artifact_cache.is_some() {
                        shell
                            .cached_remote_artifacts
                            .insert(request_for_cache, fetched.clone());
                    } else {
                        cache.remove_fetch_dir(&fetched.fetch_dir);
                        return;
                    }
                    if !shell.can_show_artifact_hover_preview()
                        || !shell
                            .artifact_hover_preview
                            .is_current_fetch(fetch_generation, &key)
                    {
                        return;
                    }
                    shell.load_resolved_artifact_preview(
                        key,
                        title,
                        fetched.resolved_artifact,
                        Some(fetch_generation),
                        cx,
                    );
                }
                Err(err) => {
                    if matches!(err, RemoteArtifactError::RemoteNotFound { .. }) {
                        shell.prune_missing_discovered_artifact(
                            key.session_id,
                            &key.dedup_key,
                            Some(expected_last_seen_seq),
                            Some(&request_for_cache),
                            cx,
                        );
                        return;
                    }
                    if shell.can_show_artifact_hover_preview()
                        && shell.artifact_hover_preview.complete_preview_error(
                            fetch_generation,
                            &key,
                            err.to_string(),
                        )
                    {
                        shell.artifact_preview_host.close();
                        shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Opens or focuses the single-instance Settings window so the user can configure remote Hosts (`#169`).
    pub(crate) fn open_settings_window(&mut self, cx: &mut Context<Self>) {
        self.refresh_local_addon_statuses(cx);
        let slot = Rc::clone(&self.settings_slot);
        let settings_window_id = Rc::clone(&self.settings_window_id);
        cx.spawn(async move |this, cx| {
            let _ = cx.update(|cx| {
                if let Some(cockpit) = this.upgrade() {
                    settings_window::open_or_focus_settings_window(
                        &cockpit,
                        &slot,
                        &settings_window_id,
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// Opens a chat-discovered HTML Artifact in the system browser, pulling remote-Host items over SSH `ControlPersist` (`#104`, `#133`, `#169`).
    pub(crate) fn open_discovered_artifact(
        &mut self,
        item: DiscoveredArtifact,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.buddy_picker = None;
        self.dismiss_artifact_hover_preview_internal();
        if let Some((request, fallback_host)) = self.remote_request_for_discovered_artifact(&item) {
            let artifact_origin = (ArtifactPreviewKey::from_artifact(&item), item.last_seen_seq);
            self.start_remote_artifact_fetch(
                request,
                item.title,
                fallback_host.as_deref(),
                Some(artifact_origin),
                cx,
            );
            self.focus_handle.focus(window);
            cx.notify();
            return;
        }
        match item.target {
            DiscoveredArtifactTarget::FilePath(path) => {
                let cwd = self
                    .runtime
                    .controller()
                    .session(item.session_id)
                    .and_then(|session| session.working_directory.as_deref());
                let resolved_path = resolve_relative_artifact_path(&path, cwd);
                self.remote_artifact_fetch.invalidate();
                match ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlFile(
                    resolved_path.clone(),
                )) {
                    Ok(resolved) => {
                        let open_path = match (resolved.root_dir(), resolved.entry_relative_path())
                        {
                            (Some(root), Some(entry)) => {
                                root.join(entry).to_string_lossy().into_owned()
                            }
                            _ => resolved_path,
                        };
                        self.artifact_panel.clear_error();
                        self.open_local_path_in_system_with_banner(&open_path, true, cx);
                    }
                    Err(ArtifactError::PathNotFound { .. }) => {
                        self.artifact_panel.clear_error();
                        self.prune_missing_discovered_artifact(
                            item.session_id,
                            &item.dedup_key,
                            Some(item.last_seen_seq),
                            None,
                            cx,
                        );
                    }
                    Err(err) => {
                        let message = err.to_string();
                        self.artifact_panel.set_error(message.clone());
                        self.last_error = Some(message);
                    }
                }
            }
            DiscoveredArtifactTarget::Url(url) => {
                if is_safe_openable_url(&url) {
                    self.artifact_panel.clear_error();
                    cx.open_url(&url);
                }
            }
            DiscoveredArtifactTarget::RemotePull { .. } => {}
        }
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Expands `~/` on a local HTML artifact path and opens it in the system browser, surfacing any error in both `last_error` and the Artifacts tab banner.
    fn open_local_artifact_path_in_browser(&mut self, resolved_path: &str, cx: &mut Context<Self>) {
        self.remote_artifact_fetch.invalidate();
        match expand_tilde_path(resolved_path) {
            Ok(expanded) => {
                self.artifact_panel.clear_error();
                self.open_local_path_in_system_with_banner(&expanded.to_string_lossy(), true, cx);
            }
            Err(err) => {
                let message = err.to_string();
                self.artifact_panel.set_error(message.clone());
                self.last_error = Some(message);
            }
        }
    }

    /// Validates allowlist (with optional originating Session fallback) and remote path upfront (`PROG-064`),
    /// then pulls the remote HTML artifact over SSH into the persistent session cache and opens it in the system browser.
    ///
    /// Retains every successful `fetch-<id>` directory inside `RemoteArtifactCache` until app quit
    /// so previously opened browser tabs remain readable and refreshable across multiple opens.
    fn start_remote_artifact_fetch(
        &mut self,
        request: RemoteArtifactRequest,
        display_title: String,
        fallback_host: Option<&str>,
        artifact_origin: Option<(ArtifactPreviewKey, u64)>,
        cx: &mut Context<Self>,
    ) {
        let (host_config, resolved_request) = match resolve_remote_artifact_request(
            &request,
            fallback_host,
            &self.remote_host_configs,
        ) {
            Ok(resolved) => resolved,
            Err(err) => {
                self.remote_artifact_fetch.invalidate();
                self.artifact_panel.set_remote_error(&err);
                let mut req = ToastRequest::new(ToastKind::Error, "Remote Host error")
                    .with_body(err.to_string())
                    .with_dedupe_key(format!("remote-artifact-error:{err}"));
                if self.artifact_panel.show_configure_hosts() {
                    req = req.with_action(ToastActionButton::configure_settings());
                }
                let _ = self.push_toast(req, cx);
                return;
            }
        };
        if let Err(err) = build_remote_artifact_fetch_command(&resolved_request) {
            self.remote_artifact_fetch.invalidate();
            self.artifact_panel.set_remote_error(&err);
            return;
        }
        let loading_label = format!(
            "Pulling '{display_title}' from {}…",
            host_config.id.as_str()
        );

        let cache = match self.ensure_remote_artifact_cache() {
            Ok(cache) => cache,
            Err(err) => {
                self.remote_artifact_fetch.invalidate();
                self.artifact_panel.set_remote_error(&err);
                return;
            }
        };

        let generation = self.remote_artifact_fetch.begin_fetch(loading_label);
        self.artifact_panel.clear_error();
        let remote_host_configs = self.remote_host_configs.clone();
        let cache_for_task = Arc::clone(&cache);
        let request_for_cache = resolved_request.clone();

        cx.spawn(async move |this, cx| {
            let fetch_result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                fetch_remote_artifact(&resolved_request, &remote_host_configs, &cache_for_task)
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                let is_current = shell.remote_artifact_fetch.finish_if_current(generation);
                if !is_current {
                    if let Ok(fetched) = &fetch_result {
                        cache.remove_fetch_dir(&fetched.fetch_dir);
                    } else if matches!(fetch_result, Err(RemoteArtifactError::RemoteNotFound { .. }))
                        && let Some((key, expected_seq)) = artifact_origin
                    {
                        shell.prune_missing_discovered_artifact(
                            key.session_id,
                            &key.dedup_key,
                            Some(expected_seq),
                            Some(&request_for_cache),
                            cx,
                        );
                    }
                    return;
                }
                match fetch_result {
                    Ok(fetched) => {
                        if shell.remote_artifact_cache.is_some() {
                            shell
                                .cached_remote_artifacts
                                .insert(request_for_cache, fetched.clone());
                        }
                        shell.artifact_panel.clear_error();
                        shell.open_local_path_in_system_with_banner(
                            &fetched.local_path.to_string_lossy(),
                            true,
                            cx,
                        );
                    }
                    Err(err) => {
                        if matches!(err, RemoteArtifactError::RemoteNotFound { .. })
                            && let Some((key, expected_seq)) = artifact_origin
                        {
                            shell.artifact_panel.clear_error();
                            shell.prune_missing_discovered_artifact(
                                key.session_id,
                                &key.dedup_key,
                                Some(expected_seq),
                                Some(&request_for_cache),
                                cx,
                            );
                        } else {
                            shell.artifact_panel.set_remote_error(&err);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens a terminal right-click smart HTML path or `file://` HTML target in the system browser (pulling over SSH when on a remote Host).
    pub(crate) fn open_smart_target_in_browser(
        &mut self,
        target: SmartCopyTarget,
        cx: &mut Context<Self>,
    ) {
        self.buddy_picker = None;
        match target {
            SmartCopyTarget::Url(url) => {
                if let Some(path) = file_url_to_html_path(&url) {
                    self.open_terminal_path_in_browser(&path, cx);
                } else if is_safe_openable_url(&url) {
                    cx.open_url(&url);
                }
            }
            SmartCopyTarget::Path(raw_path) => {
                self.open_terminal_path_in_browser(&raw_path, cx);
            }
        }
        cx.notify();
    }

    /// Resolves a terminal-selected HTML file path against the active Session's Host and working directory before opening in the system browser.
    fn open_terminal_path_in_browser(&mut self, raw_path: &str, cx: &mut Context<Self>) {
        let local_host_id = self.runtime.local_host_id().clone();
        let active_session = self
            .runtime
            .controller()
            .active_session_id()
            .and_then(|id| self.runtime.controller().session(id))
            .map(|session| (session.host_id.clone(), session.working_directory.clone()));
        let (session_host_id, cwd) =
            active_session.unwrap_or_else(|| (local_host_id.clone(), None));
        let normalized =
            normalize_html_artifact_path(raw_path).unwrap_or_else(|| raw_path.trim().to_string());
        let resolved_path = resolve_relative_artifact_path(&normalized, cwd.as_deref());
        if session_host_id != local_host_id {
            let host = session_host_id.as_str().to_string();
            let display_title = Path::new(&resolved_path)
                .file_stem()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .map_or_else(|| resolved_path.clone(), ToOwned::to_owned);
            let _ = self.ensure_artifact_panel_open(cx);
            self.start_remote_artifact_fetch(
                RemoteArtifactRequest::RemoteFile {
                    host,
                    remote_path: resolved_path,
                },
                display_title,
                None,
                None,
                cx,
            );
            return;
        }
        self.open_local_artifact_path_in_browser(&resolved_path, cx);
    }

    /// Sets ambient bar visibility from Settings, control commands, or shortcuts, persisting `ambient.json` and updating the 24 FPS timer (`RULE-027`).
    pub(crate) fn set_ambient_visible(
        &mut self,
        visible: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        if self.ambient_sliver.is_visible() == visible {
            return Ok(());
        }
        self.ambient_sliver.set_visible(visible)?;
        self.persist_ambient_state_now();
        self.last_error = None;
        self.reschedule_deadline_timer(cx);
        cx.notify();
        Ok(())
    }

    /// Toggles ambient bar visibility from `SettingsWindow` without shifting focus away from Settings (`RULE-027`).
    pub(crate) fn toggle_ambient_visible(&mut self, cx: &mut Context<Self>) {
        let next_visible = !self.ambient_sliver.is_visible();
        if let Err(err) = self.set_ambient_visible(next_visible, cx) {
            self.last_error = Some(err.to_string());
            cx.notify();
        }
    }

    /// Applies a non-persisted hover preview of built-in `preset` to the top Ambient bar without writing `ambient.json`.
    pub(crate) fn preview_ambient_preset(&mut self, preset: AmbientPreset, cx: &mut Context<Self>) {
        if self.ambient_sliver.set_preview_preset(preset) {
            self.notify_panels(PanelDirtyMask::AMBIENT, cx);
        }
    }

    /// Clears an active built-in hover preview only if it still targets `preset` (hover-leave race guard).
    pub(crate) fn clear_ambient_preset_preview(
        &mut self,
        preset: AmbientPreset,
        cx: &mut Context<Self>,
    ) {
        if self.ambient_sliver.clear_preview_if_preset(preset) {
            self.notify_panels(PanelDirtyMask::AMBIENT, cx);
        }
    }

    /// Applies a non-persisted hover preview of custom ambient `ambient_id` to the top Ambient bar without writing `ambient.json`.
    pub(crate) fn preview_custom_ambient(&mut self, ambient_id: &str, cx: &mut Context<Self>) {
        let Some(spec) = self.assets.ambient(ambient_id).cloned() else {
            return;
        };
        if self
            .ambient_sliver
            .set_preview_custom_ambient(Arc::new(spec))
        {
            self.notify_panels(PanelDirtyMask::AMBIENT, cx);
        }
    }

    /// Clears an active custom ambient hover preview only if it still targets `ambient_id` (hover-leave race guard).
    pub(crate) fn clear_custom_ambient_preview(
        &mut self,
        ambient_id: &str,
        cx: &mut Context<Self>,
    ) {
        if self.ambient_sliver.clear_preview_if_custom(ambient_id) {
            self.notify_panels(PanelDirtyMask::AMBIENT, cx);
        }
    }

    /// Clears any active hover preview on the top Ambient bar and repaints it if the rendered style changed.
    pub(crate) fn clear_ambient_preview(&mut self, cx: &mut Context<Self>) {
        if self.ambient_sliver.clear_preview() {
            self.notify_panels(PanelDirtyMask::AMBIENT, cx);
        }
    }

    /// Switches the active ambient visualization preset, clears any hover preview, persists `ambient.json`, and notifies observers (`RULE-027`).
    pub(crate) fn set_ambient_preset(&mut self, preset: AmbientPreset, cx: &mut Context<Self>) {
        let changed = self.ambient_sliver.preset() != preset
            || self.ambient_sliver.custom_ambient_id().is_some();
        let had_preview = self.ambient_sliver.is_previewing();
        self.ambient_sliver.set_preset(preset);
        if changed {
            self.persist_ambient_state_now();
        }
        if changed || had_preview {
            cx.notify();
        }
    }

    /// Switches the active ambient bar to a saved custom procedural ambient and persists `ambient.json` (`RULE-027`).
    pub(crate) fn set_custom_ambient(&mut self, ambient_id: &str, cx: &mut Context<Self>) {
        let Some(spec) = self.assets.ambient(ambient_id).cloned() else {
            return;
        };
        self.ambient_sliver.set_custom_ambient(Arc::new(spec));
        self.persist_ambient_state_now();
        cx.notify();
    }

    /// Immediately switches the ambient visualization to a saved custom ambient from the main cockpit popover and persists `ambient.json`.
    pub(crate) fn select_custom_ambient(
        &mut self,
        ambient_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_custom_ambient(ambient_id, cx);
        self.focus_handle.focus(window);
    }

    /// Toggles the optional top-middle native ambient visualization bar (`Cmd+Shift+V`),
    /// retiring GPU frame textures when hidden, updating the 24 FPS deadline timer, and persisting visibility + preset.
    pub(crate) fn toggle_ambient_sliver(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next_visible = !self.ambient_sliver.is_visible();
        match self.set_ambient_visible(next_visible, cx) {
            Ok(()) => {
                self.dismiss_transient_overlays();
                self.focus_handle.focus(window);
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    /// Toggles the floating ambient style picker and hide popover anchored beneath `#ambient-wasm-sliver`.
    pub(crate) fn toggle_ambient_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next_open = !self.ambient_sliver.is_picker_open();
        self.dismiss_transient_overlays();
        if next_open {
            let _ = self.ambient_sliver.set_picker_open(true);
        }
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Immediately switches the ambient visualization to `preset` from the main cockpit popover and persists `ambient.json`.
    pub(crate) fn select_ambient_preset(
        &mut self,
        preset: AmbientPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_ambient_preset(preset, cx);
        self.focus_handle.focus(window);
    }

    /// Cycles forward through the built-in ambient visualization presets and persists the selection.
    pub(crate) fn next_ambient_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.ambient_sliver.preset().next();
        self.set_ambient_preset(next, cx);
        self.sidebar_rename = None;
        self.sidebar_context_menu = None;
        self.buddy_picker = None;
        self.focus_handle.focus(window);
    }

    /// Serializes and enqueues the ambient sliver's visibility and chosen preset to `ambient.json` on the coalescing E-core writer.
    fn persist_ambient_state_now(&self) {
        let Some(path) = self.ambient_state_path.as_deref() else {
            return;
        };
        let payload = serialize_ambient_state(&self.ambient_sliver.state());
        self.persistence_worker.enqueue(path.to_path_buf(), payload);
    }

    /// Ensures the unified right drawer is open on the `Artifacts` tab before loading content.
    ///
    /// Returns immediately without firing drawer side-effects when `PanelSlot::Artifact` is already
    /// visible so `Auto-open` never interrupts an active resize drag or open Buddy picker.
    fn ensure_artifact_panel_open(&mut self, cx: &mut Context<Self>) -> bool {
        if self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::Artifact)
        {
            return true;
        }
        if let Err(err) = self.runtime.set_panel_visible(PanelSlot::Artifact, true) {
            self.last_error = Some(err.to_string());
            return false;
        }
        self.sync_right_drawer_side_effects(cx);
        true
    }

    /// Returns the cached monospace cell advance width, re-measuring via CoreText only on scale-factor, font-size, or font-family changes.
    fn cached_or_measure_cell_width(&mut self, window: &mut Window) -> Pixels {
        let scale_bits = window.scale_factor().to_bits();
        let render_config = self.active_terminal_render_config();
        let font_bits = render_config.sanitized_font_size_px().to_bits();
        let family_hash = render_config.font_family_hash();
        if let Some((cached_scale, cached_font, cached_family, width)) = self.cached_cell_width
            && cached_scale == scale_bits
            && cached_font == font_bits
            && cached_family == family_hash
        {
            return width;
        }
        let measured = measure_cell_width_with_config(window, &render_config);
        self.cached_cell_width = Some((scale_bits, font_bits, family_hash, measured));
        measured
    }

    /// Resizes the active PTY viewport to `bounds` when non-degenerate and returns the latest shared `Arc<TerminalSnapshot>`.
    fn resize_and_snapshot(
        &mut self,
        bounds: Bounds<gpui::Pixels>,
        cell_width_px: f32,
        cx: &mut Context<Self>,
    ) -> (
        Option<SessionId>,
        Option<Arc<TerminalSnapshot>>,
        Option<owo_mux_core::TerminalSelection>,
    ) {
        let previous_error = self.last_error.clone();
        let line_height_px = self.active_terminal_line_height_px();
        let padding_x_px = f32::from(clamp_terminal_padding_px(
            self.app_settings.terminal.padding_x_px,
        ));
        let padding_y_px = f32::from(clamp_terminal_padding_px(
            self.app_settings.terminal.padding_y_px,
        ));
        self.terminal_selection.update_geometry_with_padding(
            bounds,
            cell_width_px,
            line_height_px,
            padding_x_px,
            padding_y_px,
        );
        let width_px = f32::from(bounds.size.width);
        let height_px = f32::from(bounds.size.height);
        let mut needs_notify = false;

        // Guard against transient 0x0 or minimized bounds so live PTYs are never crushed to 1x1.
        let min_usable_width = padding_x_px * 2.0 + 1.0;
        let min_usable_height = padding_y_px * 2.0 + 1.0;
        if width_px >= min_usable_width && height_px >= min_usable_height {
            let target_size = compute_terminal_size_from_pixels_with_padding(
                width_px,
                height_px,
                cell_width_px,
                line_height_px,
                padding_x_px,
                padding_y_px,
            );
            if self.runtime.controller().sessions().is_empty() {
                self.cached_snapshot = None;
                self.snapshot_dirty = false;
                if self.terminal_selection.clear() {
                    cx.notify();
                }
                return (None, None, None);
            }
            let previous_size = self.runtime.viewport_size();
            self.runtime.set_timestamp_ms(self.elapsed_ms());
            match self.runtime.resize_viewport(target_size) {
                Ok(()) => {
                    if target_size != previous_size {
                        let had_menu = self.terminal_selection.dismiss_context_menu();
                        self.terminal_selection.clear();
                        if had_menu {
                            needs_notify = true;
                        }
                    }
                    if self.cached_snapshot.as_ref().is_none_or(|snap| {
                        snap.cols != target_size.cols() || snap.rows != target_size.rows()
                    }) {
                        self.snapshot_dirty = true;
                    }
                }
                Err(err) => {
                    self.last_error = Some(err.to_string());
                }
            }
        }

        if self.snapshot_dirty || self.cached_snapshot.is_none() {
            self.cached_snapshot = None;
            match self.runtime.active_snapshot_shared() {
                Ok(snapshot) => {
                    self.cached_snapshot = snapshot;
                    self.snapshot_dirty = false;
                }
                Err(err) => {
                    self.last_error = Some(err.to_string());
                    self.cached_snapshot = None;
                }
            }
            if self.should_blink_cursor() {
                if self.cursor_blink_next_toggle_ms.is_none() {
                    self.cursor_blink_next_toggle_ms =
                        Some(self.elapsed_ms().saturating_add(CURSOR_BLINK_HALF_PERIOD_MS));
                    self.reschedule_deadline_timer_if_sooner(cx);
                }
            } else {
                self.cursor_blink_next_toggle_ms = None;
                self.cursor_blink_visible = true;
            }
        }

        if needs_notify || self.last_error != previous_error {
            cx.notify();
        }
        let active_session_id = self.runtime.controller().active_session_id();
        let active_selection = self.terminal_selection.selection_for(active_session_id);
        (
            active_session_id,
            self.cached_snapshot.clone(),
            active_selection,
        )
    }

    /// Extracts the currently selected text from the cached active terminal snapshot, or `None` if no selection is active.
    fn selected_terminal_text(&self) -> Option<String> {
        let active_selection = self
            .terminal_selection
            .selection_for(self.runtime.controller().active_session_id());
        resolve_selected_copy_text(self.cached_snapshot.as_deref(), active_selection)
    }

    /// Writes `text` to the system clipboard when non-empty and clears any visible error banner.
    fn copy_text_to_clipboard(&mut self, text: String, cx: &mut Context<Self>) {
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            if self.last_error.take().is_some() {
                cx.notify();
            }
        }
    }

    /// Writes the active terminal selection (if any) to the system clipboard and clears `last_error`.
    fn copy_selected_terminal_text(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.selected_terminal_text() {
            self.copy_text_to_clipboard(text, cx);
        }
    }

    /// Shared executor for editable terminal selection deletion (`Backspace`/`Delete`) and cut (`Cmd+X`) (`RULE-027`).
    ///
    /// Returns `true` when the keystroke was handled (either deleted/cut or surfaced an error) and `false` when
    /// deletion was refused so `Backspace`/`Delete` can fall through to normal single-key PTY input.
    fn execute_selected_terminal_delete(
        &mut self,
        copy_to_clipboard: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let closed_menu = self.terminal_selection.dismiss_context_menu();
        if self.has_open_modal_overlay()
            || self.ambient_sliver.is_picker_open()
            || self.sidebar_context_menu.is_some()
            || self.buddy_picker.is_some()
            || (self.is_tickets_visible() && self.tickets.has_open_dispatch_launcher())
        {
            if closed_menu {
                cx.notify();
            }
            return false;
        }
        let active_id = self.runtime.controller().active_session_id();
        let Some(selection) = self.terminal_selection.selection_for(active_id) else {
            if closed_menu {
                cx.notify();
            }
            return false;
        };
        if !self.ensure_fresh_snapshot() {
            cx.stop_propagation();
            cx.notify();
            return true;
        }
        let Some(snapshot) = self.cached_snapshot.clone() else {
            if closed_menu {
                cx.notify();
            }
            return false;
        };
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        match self.runtime.cut_active_selection(&selection, &snapshot) {
            Ok(Some(cut_text)) => {
                if copy_to_clipboard {
                    self.copy_text_to_clipboard(cut_text, cx);
                }
                self.last_error = None;
                self.snapshot_dirty = true;
                self.terminal_selection.clear();
                if self.runtime.has_pending_selection_delete() {
                    self.reschedule_deadline_timer_if_sooner(cx);
                }
                cx.stop_propagation();
                cx.notify();
                true
            }
            Ok(None) => {
                if closed_menu {
                    cx.notify();
                }
                false
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                cx.stop_propagation();
                cx.notify();
                true
            }
        }
    }

    /// Attempts to delete the active editable terminal selection (`Backspace` / `Delete`), returning `true` if handled
    /// or `false` to fall through to normal single-key PTY input when refused (read-only output, collapsed chips, etc.).
    fn try_delete_selected_terminal_text(&mut self, cx: &mut Context<Self>) -> bool {
        self.execute_selected_terminal_delete(false, cx)
    }

    /// Cuts the active editable terminal selection (`Cmd+X`): copies the exact clamped editable text to the clipboard
    /// and deletes the range, remaining a strict no-op on read-only output, collapsed chips, or refused modes.
    fn cut_selected_terminal_text(&mut self, cx: &mut Context<Self>) {
        let _ = self.execute_selected_terminal_delete(true, cx);
    }

    /// Copies the active selection when non-empty, otherwise copies the trimmed visible terminal screen (`Cmd+Shift+C`).
    fn copy_visible_or_selected_terminal_text(&mut self, cx: &mut Context<Self>) {
        let active_selection = self
            .terminal_selection
            .selection_for(self.runtime.controller().active_session_id());
        match resolve_cmd_shift_c_copy_text(
            self.cached_snapshot.as_deref(),
            active_selection,
            || self.runtime.active_visible_text(),
        ) {
            Ok(Some(text)) => self.copy_text_to_clipboard(text, cx),
            Ok(None) => {}
            Err(err) => {
                self.last_error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    /// Copies the active Session's full trimmed visible screen text via `CockpitRuntime::active_visible_text`.
    fn copy_visible_terminal_text(&mut self, cx: &mut Context<Self>) {
        match self.runtime.active_visible_text() {
            Ok(Some(text)) => self.copy_text_to_clipboard(text, cx),
            Ok(None) => {}
            Err(err) => {
                self.last_error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    /// Dismisses any terminal context menu and pastes clipboard text into the active Session PTY, recording errors in `last_error`.
    fn paste_clipboard_to_active(&mut self, cx: &mut Context<Self>) {
        let closed_menu = self.terminal_selection.dismiss_context_menu();
        if let Some(item) = cx.read_from_clipboard()
            && let Some(text) = item.text()
        {
            self.paste_text_to_active(&text, cx);
        } else if closed_menu {
            cx.notify();
        }
    }

    /// Refreshes the cached snapshot if stale and selects the entire visible viewport of the active Session.
    fn select_all_terminal_text(&mut self, cx: &mut Context<Self>) {
        let Some(active_id) = self.runtime.controller().active_session_id() else {
            return;
        };
        if !self.ensure_fresh_snapshot() {
            cx.notify();
            return;
        }
        if let Some(snapshot) = self.cached_snapshot.as_deref() {
            self.terminal_selection.select_all(active_id, snapshot);
            cx.notify();
        }
    }

    /// Focuses the terminal, dismisses overlays/inline editors, and routes left mouse-down to `Cmd+Click`
    /// safe URL opening, TUI mouse reporting, Option+Click cursor positioning, or local text selection with Shift bypass.
    fn handle_terminal_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cx.has_active_drag() {
            return;
        }
        self.runtime.cancel_pending_prompt_edits();
        let active_id = self.runtime.controller().active_session_id();
        let had_open_overlay = self.has_open_overlay(active_id);
        let had_dismissible_state = had_open_overlay
            || self.sidebar_rename.is_some()
            || self.terminal_selection.selection_for(active_id).is_some();
        self.focus_terminal_from_pointer(window, cx);
        self.terminal_selection.dismiss_context_menu();

        let Some(active_id) = active_id else {
            self.terminal_selection.clear();
            cx.notify();
            return;
        };
        if is_cmd_click_open_url_gesture(event.click_count, to_key_modifiers(event.modifiers)) {
            self.terminal_selection.clear();
            if !had_open_overlay
                && let Some(link) = self.resolve_terminal_link_at(event.position)
            {
                self.last_error = None;
                cx.open_url(&link.url);
            }
            self.hovered_terminal_link = None;
            cx.notify();
            return;
        }
        let mouse_tracking = self.query_active_mouse_tracking(cx);
        if mouse_tracking && !event.modifiers.shift {
            if had_open_overlay {
                cx.notify();
                return;
            }
            self.forward_terminal_mouse_press(active_id, TerminalMouseButton::Left, event, cx);
            return;
        }
        let Some(cell) = self
            .cached_snapshot
            .as_deref()
            .and_then(|snapshot| self.terminal_selection.hit_test(event.position, snapshot))
        else {
            self.terminal_selection.clear();
            cx.notify();
            return;
        };

        let is_option_click = !mouse_tracking
            && event.click_count == 1
            && event.modifiers.alt
            && !event.modifiers.shift
            && !event.modifiers.control
            && !event.modifiers.platform;
        if is_option_click {
            self.terminal_selection.clear();
            self.dispatch_click_to_cursor(cell, ClickCursorTrigger::OptionClick, cx);
            cx.notify();
            return;
        }

        self.terminal_selection.handle_left_mouse_down(
            active_id,
            cell,
            event.click_count,
            should_extend_selection_on_shift_click(event.modifiers.shift, mouse_tracking),
        );
        let is_plain_single_click = !mouse_tracking
            && !had_dismissible_state
            && event.click_count == 1
            && !event.modifiers.shift
            && !event.modifiers.alt
            && !event.modifiers.control
            && !event.modifiers.platform;
        if is_plain_single_click {
            self.terminal_selection.arm_click_to_cursor(active_id, cell);
        }
        cx.notify();
    }

    /// Focuses the terminal and forwards middle mouse-down to TUI mouse reporting unless bypassed with Shift.
    fn handle_terminal_middle_click(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cx.has_active_drag() {
            return;
        }
        self.runtime.cancel_pending_prompt_edits();
        let active_id = self.runtime.controller().active_session_id();
        let had_open_overlay = self.has_open_overlay(active_id);
        self.focus_terminal_from_pointer(window, cx);
        self.terminal_selection.dismiss_context_menu();
        let Some(active_id) = active_id else {
            return;
        };
        if !had_open_overlay && self.query_active_mouse_tracking(cx) && !event.modifiers.shift {
            self.forward_terminal_mouse_press(active_id, TerminalMouseButton::Middle, event, cx);
        } else {
            cx.notify();
        }
    }

    /// Focuses the terminal and either forwards right mouse-down to TUI mouse reporting or opens the contextual smart-copy menu at the clicked cell.
    fn handle_terminal_right_click(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cx.has_active_drag() {
            return;
        }
        self.runtime.cancel_pending_prompt_edits();
        let active_id = self.runtime.controller().active_session_id();
        let had_open_overlay = self.has_open_overlay(active_id);
        self.focus_terminal_from_pointer(window, cx);
        self.terminal_selection.dismiss_context_menu();
        self.hovered_terminal_link = None;
        if let Some(active_id) = active_id {
            if !had_open_overlay && self.query_active_mouse_tracking(cx) && !event.modifiers.shift {
                self.forward_terminal_mouse_press(active_id, TerminalMouseButton::Right, event, cx);
                return;
            }
            let cell = if self.ensure_fresh_snapshot() {
                self.cached_snapshot
                    .as_ref()
                    .and_then(|snapshot| self.terminal_selection.hit_test(event.position, snapshot))
            } else {
                None
            };
            let (target, word, line, output_block) = if let (Some(snapshot), Some(clicked_cell)) =
                (self.cached_snapshot.as_ref(), cell)
            {
                let osc8_hyperlink = match self
                    .runtime
                    .active_hyperlink_at(clicked_cell.col, clicked_cell.row)
                {
                    Ok(uri) => uri,
                    Err(err) => {
                        self.last_error = Some(err.to_string());
                        None
                    }
                };
                let output_block = match self.runtime.active_output_block_at(Some(clicked_cell.row))
                {
                    Ok(output) => output,
                    Err(err) => {
                        self.last_error = Some(err.to_string());
                        None
                    }
                };
                (
                    resolve_smart_copy_target(snapshot, clicked_cell, osc8_hyperlink.as_deref()),
                    extract_word_at(snapshot, clicked_cell),
                    extract_logical_line_at(snapshot, clicked_cell),
                    output_block,
                )
            } else {
                let output_block = match self.runtime.active_output_block_at(None) {
                    Ok(output) => output,
                    Err(err) => {
                        self.last_error = Some(err.to_string());
                        None
                    }
                };
                (None, None, None, output_block)
            };
            self.terminal_selection.open_context_menu(
                active_id,
                TerminalContextMenuState {
                    position: event.position,
                    target,
                    word,
                    line,
                    output_block,
                },
            );
        }
        cx.notify();
    }

    /// Updates right-drawer width from a window-level capture pointer move while dragging the resize divider.
    fn handle_resize_drag_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let viewport_width_px = f32::from(window.viewport_size().width);
        let sidebar_width_px = self.current_sidebar_width_px();
        let changed = self.right_drawer_resize.handle_mouse_move(
            f32::from(event.position.x),
            event.dragging(),
            viewport_width_px,
            sidebar_width_px,
        );
        if !self.right_drawer_resize.is_dragging() {
            self.artifact_panel.invalidate_bounds();
        }
        if changed {
            cx.notify();
        }
    }

    /// Updates an armed or active Sidebar Session or Folder drag from a capture or root pointer move,
    /// returning `true` when a drag interaction consumed the event.
    fn handle_sidebar_drag_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(mut drag) = self.sidebar_drag.clone() else {
            return false;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.sidebar_drag = None;
            cx.notify();
            return true;
        }
        let controller = self.runtime.controller();
        let resolved = match &drag.source {
            SidebarDragSource::Session(session_id) => {
                let sessions = controller.sessions();
                let session_count = sessions.len();
                let can_drag = session_count > 1 || !controller.folders().is_empty();
                can_drag
                    .then(|| {
                        sessions
                            .iter()
                            .position(|session| session.id == *session_id)
                            .map(|index| (index, session_count))
                    })
                    .flatten()
            }
            SidebarDragSource::Folder(folder_id) => {
                let folders = controller.folders();
                let folder_count = folders.len();
                (folder_count > 1)
                    .then(|| {
                        folders
                            .iter()
                            .position(|folder| folder.id == *folder_id)
                            .map(|index| (index, folder_count))
                    })
                    .flatten()
            }
        };
        let Some((current_source_index, item_count)) = resolved else {
            self.sidebar_drag = None;
            cx.notify();
            return true;
        };
        drag.source_index = current_source_index;
        let spans = self.sidebar_item_spans.borrow();
        let visual_changed = drag.update_pointer(f32::from(event.position.y), &spans, item_count);
        drop(spans);
        self.sidebar_drag = Some(drag);
        if visual_changed {
            cx.notify();
        }
        true
    }

    /// Finalizes an armed or active Sidebar Session or Folder drag on left mouse-up, committing any reorder,
    /// folder assignment, new-folder grouping, or sub-threshold folder collapse toggle and persisting `sessions.json`;
    /// returns `true` when consumed.
    fn handle_sidebar_drag_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.button != MouseButton::Left || self.sidebar_drag.is_none() {
            return false;
        }
        match commit_sidebar_drag_drop(
            &mut self.sidebar_drag,
            &mut self.runtime,
            &mut self.live_saved_session_slots,
            &mut self.user_reordered_sessions,
        ) {
            Ok(SidebarDragCommitOutcome::CreatedFolder(folder_id)) => {
                self.last_error = None;
                self.persist_sessions_now();
                if self.sidebar_mode == SidebarMode::Expanded {
                    self.start_folder_rename(&folder_id, window, cx);
                    return true;
                }
            }
            Ok(SidebarDragCommitOutcome::ToggleFolder(folder_id)) => {
                self.toggle_folder_collapsed(&folder_id, cx);
                return true;
            }
            Ok(SidebarDragCommitOutcome::Moved) => {
                self.last_error = None;
                self.persist_sessions_now();
            }
            Ok(SidebarDragCommitOutcome::NoOp) => {}
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
        true
    }

    /// Resolves a safe browser-openable terminal link and its viewport cell underline spans at `position`.
    fn resolve_terminal_link_at(&mut self, position: Point<Pixels>) -> Option<TerminalLinkSpan> {
        let active_id = self.runtime.controller().active_session_id()?;
        if self.has_open_overlay(Some(active_id))
            || !self.terminal_selection.contains_point(position)
            || !self.ensure_fresh_snapshot()
        {
            return None;
        }
        let snapshot = Arc::clone(self.cached_snapshot.as_ref()?);
        let cell = self.terminal_selection.hit_test(position, &snapshot)?;
        resolve_cmd_hover_link(&snapshot, cell, |col, row| {
            match self.runtime.active_hyperlink_at(col, row) {
                Ok(uri) => uri,
                Err(err) => {
                    self.last_error = Some(err.to_string());
                    None
                }
            }
        })
    }

    /// Recomputes `hovered_terminal_link` for `(position, modifiers)`, notifying only the terminal panel when it changes.
    fn update_hovered_terminal_link(
        &mut self,
        position: Option<Point<Pixels>>,
        modifiers: KeyModifiers,
        cx: &mut Context<Self>,
    ) {
        let next_link = if is_cmd_link_modifier_active(modifiers)
            && !self.terminal_selection.is_dragging()
            && !self.right_drawer_resize.is_dragging()
            && self.sidebar_drag.is_none()
            && !cx.has_active_drag()
        {
            position.and_then(|pos| self.resolve_terminal_link_at(pos))
        } else {
            None
        };
        if self.hovered_terminal_link != next_link {
            self.hovered_terminal_link = next_link;
            self.notify_panels(PanelDirtyMask::TERMINAL, cx);
        }
    }

    /// Clears `hovered_terminal_link` (and optionally `last_terminal_pointer_position`), notifying only on state change.
    fn clear_hovered_terminal_link(&mut self, clear_pointer_pos: bool, cx: &mut Context<Self>) {
        if clear_pointer_pos {
            self.last_terminal_pointer_position = None;
        }
        if self.hovered_terminal_link.take().is_some() {
            self.notify_panels(PanelDirtyMask::TERMINAL, cx);
        }
    }

    /// Tracks the latest pointer coordinate over the terminal canvas and refreshes `Cmd`-hovered link state.
    fn handle_terminal_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.last_terminal_pointer_position = Some(event.position);
        self.update_hovered_terminal_link(
            Some(event.position),
            to_key_modifiers(event.modifiers),
            cx,
        );
    }

    /// Refreshes or clears `Cmd`-hovered terminal link underlines and preview immediately when modifier keys change.
    fn handle_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = to_key_modifiers(event.modifiers);
        if !is_cmd_link_modifier_active(modifiers) {
            self.clear_hovered_terminal_link(false, cx);
            return;
        }
        let pointer_pos = self.last_terminal_pointer_position;
        self.update_hovered_terminal_link(pointer_pos, modifiers, cx);
    }

    /// Routes root pointer movement to active right-drawer resize drags and Sidebar Session/Folder drags first, falling back to terminal text selection drags.
    fn handle_root_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mouse_hidden_while_typing {
            self.mouse_hidden_while_typing = false;
            self.notify_panels(PanelDirtyMask::TERMINAL, cx);
        }
        if self.right_drawer_resize.is_dragging() {
            self.clear_hovered_terminal_link(true, cx);
            self.handle_resize_drag_mouse_move(event, window, cx);
            return;
        }
        if self.handle_sidebar_drag_mouse_move(event, cx) {
            self.clear_hovered_terminal_link(true, cx);
            return;
        }
        if cx.has_active_drag() {
            self.clear_hovered_terminal_link(true, cx);
            self.terminal_selection.end_drag();
            return;
        }
        let active_id = self.runtime.controller().active_session_id();
        if self.terminal_selection.is_dragging() {
            self.clear_hovered_terminal_link(false, cx);
            if self.terminal_selection.handle_mouse_drag(
                active_id,
                event.position,
                event.dragging(),
                self.cached_snapshot.as_deref(),
            ) {
                cx.notify();
            }
            return;
        }
        if !self.terminal_selection.contains_point(event.position) {
            self.clear_hovered_terminal_link(true, cx);
        }

        if let Some(button) = self.terminal_selection.reported_button_for(active_id) {
            let still_held =
                event.pressed_button.and_then(to_terminal_mouse_button) == Some(button);
            if !still_held {
                let _ = self
                    .terminal_selection
                    .take_reported_button_if_matches(active_id, button);
                self.dispatch_terminal_mouse_event(
                    TerminalMouseAction::Release,
                    Some(button),
                    event.modifiers,
                    event.position,
                    false,
                    true,
                    cx,
                );
                return;
            }
            self.dispatch_terminal_mouse_event(
                TerminalMouseAction::Motion,
                Some(button),
                event.modifiers,
                event.position,
                true,
                false,
                cx,
            );
            return;
        }

        if !event.modifiers.shift
            && !self.has_open_overlay(active_id)
            && self.terminal_selection.contains_point(event.position)
            && self.query_active_mouse_tracking(cx)
        {
            self.dispatch_terminal_mouse_event(
                TerminalMouseAction::Motion,
                None,
                event.modifiers,
                event.position,
                false,
                false,
                cx,
            );
        }
    }

    /// Finalizes any active right-drawer resize drag, TUI mouse release reporting, local text-selection drag, or plain zero-drag single click-to-position cursor.
    fn handle_root_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.right_drawer_resize.end_drag() {
            self.artifact_panel.invalidate_bounds();
            cx.notify();
            return;
        }
        if self.handle_sidebar_drag_mouse_up(event, window, cx) {
            return;
        }
        let active_id = self.runtime.controller().active_session_id();
        if let Some(button) = to_terminal_mouse_button(event.button)
            && self
                .terminal_selection
                .take_reported_button_if_matches(active_id, button)
        {
            self.dispatch_terminal_mouse_event(
                TerminalMouseAction::Release,
                Some(button),
                event.modifiers,
                event.position,
                false,
                true,
                cx,
            );
            return;
        }

        if event.button != MouseButton::Left {
            return;
        }

        let was_dragging_selection = self.terminal_selection.is_dragging();
        if let Some(target_cell) = self.terminal_selection.take_click_to_cursor_target(
            active_id,
            event.position,
            self.cached_snapshot.as_deref(),
        ) {
            self.dispatch_click_to_cursor(target_cell, ClickCursorTrigger::PlainClick, cx);
        } else if was_dragging_selection && self.app_settings.terminal.copy_on_select {
            self.copy_active_terminal_selection_to_clipboard(cx);
        }
    }

    /// Copies the active terminal text selection to the macOS clipboard when non-empty.
    fn copy_active_terminal_selection_to_clipboard(&self, cx: &mut Context<Self>) {
        let active_id = self.runtime.controller().active_session_id();
        let selection = self.terminal_selection.selection_for(active_id);
        if let Some(text) = resolve_selected_copy_text(self.cached_snapshot.as_deref(), selection) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Returns `true` when any modal, floating menu, or popover overlay is open above the terminal surface.
    fn has_open_overlay(&self, active_id: Option<SessionId>) -> bool {
        self.has_open_modal_overlay()
            || self.ambient_sliver.is_picker_open()
            || self.sidebar_context_menu.is_some()
            || self.buddy_picker.is_some()
            || self.tickets.has_open_runbook_popover()
            || self
                .terminal_selection
                .context_menu_for(active_id)
                .is_some()
    }

    /// Refreshes `cached_snapshot` from the active terminal engine when marked dirty or uninitialized, returning `false` on error.
    fn ensure_fresh_snapshot(&mut self) -> bool {
        if !self.snapshot_dirty && self.cached_snapshot.is_some() {
            return true;
        }
        self.cached_snapshot = None;
        match self.runtime.active_snapshot_shared() {
            Ok(snapshot) => {
                self.cached_snapshot = snapshot;
                self.snapshot_dirty = false;
                true
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                false
            }
        }
    }

    /// Focuses the terminal surface, dismisses non-terminal overlays, and stops event propagation.
    fn focus_terminal_from_pointer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window);
        self.ambient_sliver.set_picker_open(false);
        self.sidebar_rename = None;
        self.sidebar_context_menu = None;
        self.buddy_picker = None;
        self.tickets.dismiss_runbook_popover();
        cx.stop_propagation();
    }

    /// Queries whether the active Session's terminal currently has mouse tracking enabled, recording any backend error.
    fn query_active_mouse_tracking(&mut self, cx: &mut Context<Self>) -> bool {
        match self.runtime.active_mouse_tracking_enabled() {
            Ok(enabled) => enabled,
            Err(err) => {
                self.last_error = Some(err.to_string());
                cx.notify();
                false
            }
        }
    }

    /// Forwards a mouse button press to the active TUI terminal and records the button only when reporting succeeds.
    fn forward_terminal_mouse_press(
        &mut self,
        active_id: SessionId,
        button: TerminalMouseButton,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        self.terminal_selection.clear();
        if self.dispatch_terminal_mouse_event(
            TerminalMouseAction::Press,
            Some(button),
            event.modifiers,
            event.position,
            true,
            false,
            cx,
        ) {
            self.terminal_selection
                .begin_reported_button(active_id, button);
        }
        cx.notify();
    }

    /// Hit-tests `position`, builds a `TerminalMouseEvent`, and sends it to the active Session's PTY.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_terminal_mouse_event(
        &mut self,
        action: TerminalMouseAction,
        button: Option<TerminalMouseButton>,
        modifiers: gpui::Modifiers,
        position: Point<Pixels>,
        any_button_pressed: bool,
        notify_on_send: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((surface, surface_x_px, surface_y_px, cell)) =
            self.cached_snapshot.as_deref().and_then(|snapshot| {
                self.terminal_selection
                    .mouse_surface_and_position(position, snapshot)
            })
        else {
            return false;
        };
        let mouse_event = TerminalMouseEvent {
            action,
            button,
            modifiers: to_key_modifiers(modifiers),
            surface_x_px,
            surface_y_px,
            cell,
            any_button_pressed,
        };
        match self
            .runtime
            .send_mouse_event_to_active(&mouse_event, surface)
        {
            Ok(true) => {
                self.last_error = None;
                self.snapshot_dirty = true;
                if notify_on_send {
                    cx.notify();
                }
                true
            }
            Ok(false) => false,
            Err(err) => {
                self.last_error = Some(err.to_string());
                cx.notify();
                false
            }
        }
    }

    /// Refreshes the active snapshot and dispatches safe immediate or 2-phase click-to-position cursor arrows for `cell`.
    fn dispatch_click_to_cursor(
        &mut self,
        cell: owo_mux_core::TerminalCellPoint,
        trigger: ClickCursorTrigger,
        cx: &mut Context<Self>,
    ) {
        if !self.ensure_fresh_snapshot() {
            cx.notify();
            return;
        }
        if let Some(snapshot) = self.cached_snapshot.as_deref() {
            self.runtime.set_timestamp_ms(self.elapsed_ms());
            match self
                .runtime
                .click_to_position_active_cursor(cell, snapshot, trigger)
            {
                Ok(true) => {
                    self.last_error = None;
                    self.snapshot_dirty = true;
                    if self.runtime.has_pending_cursor_move() {
                        self.reschedule_deadline_timer_if_sooner(cx);
                    }
                    cx.notify();
                }
                Ok(false) => {}
                Err(err) => {
                    self.last_error = Some(err.to_string());
                    cx.notify();
                }
            }
        }
    }

    /// Handles macOS Finder file/folder drops onto the center Terminal Panel, pasting local paths
    /// immediately or staging asynchronously over warm OpenSSH `ControlPersist` for remote Sessions.
    fn handle_terminal_file_drop(
        &mut self,
        external_paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window);
        self.buddy_picker = None;
        self.ambient_sliver.set_picker_open(false);
        self.terminal_selection.end_drag();
        self.terminal_selection.dismiss_context_menu();

        let dropped_paths = external_paths.paths().to_vec();
        if dropped_paths.is_empty() {
            cx.notify();
            return;
        }

        let Some(target_session_id) = self.runtime.controller().active_session_id() else {
            cx.notify();
            return;
        };
        let Some(host_snapshot) = self
            .runtime
            .controller()
            .session(target_session_id)
            .and_then(|session| {
                self.runtime
                    .controller()
                    .hosts()
                    .iter()
                    .find(|host| host.id == session.host_id)
            })
            .cloned()
        else {
            cx.notify();
            return;
        };

        match host_snapshot.kind {
            HostKind::Local => match format_dropped_paths(&dropped_paths) {
                Ok(formatted) => {
                    self.deliver_dropped_paste_to_session(target_session_id, &formatted, true);
                    cx.notify();
                }
                Err(err) => {
                    self.last_error = Some(err.to_string());
                    cx.notify();
                }
            },
            HostKind::RemoteSsh { alias } => {
                let drop_seq = self.next_file_drop_sequence;
                let Some(next_seq) = self.next_file_drop_sequence.checked_add(1) else {
                    self.last_error = Some(CoreError::ArithmeticOverflow.to_string());
                    cx.notify();
                    return;
                };
                self.next_file_drop_sequence = next_seq;
                let drop_id = next_drop_id(drop_seq);
                let host_label = host_snapshot.id.as_str().to_string();
                let remote_config = self.remote_host_configs.get(&host_snapshot.id).cloned();

                self.in_flight_remote_drops
                    .insert(drop_seq, host_label.clone());
                cx.notify();

                cx.spawn(async move |this, cx| {
                    let staging_result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                        stage_dropped_paths_to_remote(
                            &dropped_paths,
                            &alias,
                            &host_label,
                            remote_config.as_ref(),
                            &drop_id,
                        )
                    })
                    .await;

                    let _ = this.update(cx, |shell, cx| {
                        shell.in_flight_remote_drops.remove(&drop_seq);
                        match staging_result {
                            Ok(staged) => {
                                shell.deliver_dropped_paste_to_session(
                                    target_session_id,
                                    &staged.formatted_paste,
                                    false,
                                );
                            }
                            Err(err) => {
                                shell.last_error = Some(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    /// Pastes formatted dropped paths into `target_session_id`, ignoring closed Sessions safely and
    /// preserving text selections in other Sessions.
    fn deliver_dropped_paste_to_session(
        &mut self,
        target_session_id: SessionId,
        formatted_paths: &str,
        clear_error_on_success: bool,
    ) {
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        match self
            .runtime
            .send_paste_to_session(target_session_id, formatted_paths)
        {
            Ok(_) => {
                if clear_error_on_success {
                    self.last_error = None;
                }
                if self.runtime.controller().active_session_id() == Some(target_session_id) {
                    self.snapshot_dirty = true;
                    self.terminal_selection.clear();
                }
            }
            Err(CoreError::UnknownSession(_)) => {}
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
    }

    /// Dispatches keyboard events to the Session close confirmation dialog, open Command Palette or Session Tracker modal, Tickets modals, inline Session rename, `Cmd` shortcuts, the open Dispatch launcher (`Enter`/`Esc`), or raw active PTY input.
    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.runtime.cancel_pending_prompt_edits();
        if self.close_confirm_modal.is_some() {
            self.handle_close_session_confirm_key_down(event, window, cx);
            return;
        }
        if self.system_monitor.is_some() {
            self.handle_system_monitor_key_down(event, window, cx);
            return;
        }
        if self.command_palette.is_some() {
            self.handle_command_palette_key_down(event, window, cx);
            return;
        }
        if self.session_tracker.is_some() {
            self.handle_session_tracker_key_down(event, window, cx);
            return;
        }
        if self.ticket_detail_modal.is_visible() || self.kanban_modal.is_visible() {
            self.handle_tickets_modal_key_down(event, window, cx);
            return;
        }
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;

        if handle_sidebar_drag_escape_key(
            &mut self.sidebar_drag,
            keystroke.key.as_str(),
            to_key_modifiers(modifiers),
        ) {
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if let Some(rename) = self.sidebar_rename.as_mut() {
            let controller = self.runtime.controller();
            let target_exists = match rename.target() {
                SidebarRenameTarget::Session(session_id) => {
                    controller.session(*session_id).is_some()
                }
                SidebarRenameTarget::Folder(folder_id) => controller.folder(folder_id).is_some(),
            };
            let rename_still_valid = self.sidebar_mode == SidebarMode::Expanded
                && controller.is_panel_visible(PanelSlot::Sidebar)
                && target_exists;
            if !rename_still_valid {
                self.sidebar_rename = None;
            } else {
                if modifiers.platform {
                    if is_refresh_all_shortcut(
                        keystroke.key.as_str(),
                        KeyModifiers {
                            control: modifiers.control,
                            alt: modifiers.alt,
                            shift: modifiers.shift,
                            platform: modifiers.platform,
                        },
                    ) {
                        self.refresh_all_and_redraw_terminal(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if !modifiers.control && !modifiers.alt && !modifiers.shift {
                        match keystroke.key.as_str() {
                            "a" => {
                                rename.select_all();
                                cx.stop_propagation();
                                cx.notify();
                            }
                            "c" => {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    rename.draft().to_string(),
                                ));
                                cx.stop_propagation();
                            }
                            "x" => {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    rename.draft().to_string(),
                                ));
                                rename.select_all();
                                rename.backspace();
                                cx.stop_propagation();
                                cx.notify();
                            }
                            "v" => {
                                if let Some(text) =
                                    cx.read_from_clipboard().and_then(|item| item.text())
                                {
                                    rename.insert_text(&text);
                                }
                                cx.stop_propagation();
                                cx.notify();
                            }
                            _ => {}
                        }
                    }
                    return;
                }

                let outcome = rename.handle_key(
                    keystroke.key.as_str(),
                    keystroke.key_char.as_deref(),
                    modifiers.control,
                    modifiers.alt,
                );
                cx.stop_propagation();
                self.apply_inline_rename_outcome(outcome, window, cx);
                return;
            }
        }

        let has_live_buddy_picker = self.buddy_picker.as_ref().is_some_and(|picker| {
            let controller = self.runtime.controller();
            controller.is_panel_visible(PanelSlot::Sidebar)
                && controller.session(picker.session_id).is_some()
        });
        if has_live_buddy_picker {
            match handle_buddy_picker_key(
                &mut self.buddy_picker,
                keystroke.key.as_str(),
                KeyModifiers {
                    control: modifiers.control,
                    alt: modifiers.alt,
                    shift: modifiers.shift,
                    platform: modifiers.platform,
                },
            ) {
                BuddyPickerKeyOutcome::Dismissed => {
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                BuddyPickerKeyOutcome::Consumed => {
                    cx.stop_propagation();
                    return;
                }
                BuddyPickerKeyOutcome::PassThrough => {}
            }
        } else if self.buddy_picker.take().is_some() {
            cx.notify();
        }

        if self.ambient_sliver.is_picker_open() {
            match route_floating_picker_key(
                true,
                keystroke.key.as_str(),
                to_key_modifiers(modifiers),
            ) {
                BuddyPickerKeyOutcome::Dismissed => {
                    self.ambient_sliver.set_picker_open(false);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                BuddyPickerKeyOutcome::Consumed => {
                    cx.stop_propagation();
                    return;
                }
                BuddyPickerKeyOutcome::PassThrough => {}
            }
        }

        if self.tickets.has_open_runbook_popover() {
            match route_floating_picker_key(
                true,
                keystroke.key.as_str(),
                to_key_modifiers(modifiers),
            ) {
                BuddyPickerKeyOutcome::Dismissed => {
                    self.tickets.dismiss_runbook_popover();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                BuddyPickerKeyOutcome::Consumed => {
                    cx.stop_propagation();
                    return;
                }
                BuddyPickerKeyOutcome::PassThrough => {}
            }
        }

        if self.sidebar_context_menu.is_some()
            && !modifiers.platform
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.shift
            && keystroke.key.as_str() == "escape"
        {
            self.sidebar_context_menu = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if self
            .terminal_selection
            .context_menu_for(self.runtime.controller().active_session_id())
            .is_some()
            && !modifiers.platform
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.shift
            && keystroke.key.as_str() == "escape"
        {
            self.terminal_selection.dismiss_context_menu();
            cx.stop_propagation();
            cx.notify();
            return;
        }

        let dispatch_launcher_open = self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::Tickets)
            && self.tickets.has_open_dispatch_launcher();

        if modifiers.platform {
            if self.handle_command_shortcut(
                keystroke.key.as_str(),
                modifiers.control,
                modifiers.alt,
                modifiers.shift,
                window,
                cx,
            ) {
                cx.stop_propagation();
            } else if !dispatch_launcher_open
                && !has_live_buddy_picker
                && !self.has_open_overlay(self.runtime.controller().active_session_id())
            {
                let input = TerminalKeyInput {
                    key: keystroke.key.clone(),
                    key_char: keystroke.key_char.clone(),
                    modifiers: to_key_modifiers(modifiers),
                };
                if encode_primary_screen_cmd_shortcut(&input, false).is_some() {
                    self.send_terminal_key_input(&input, cx);
                }
            }
            return;
        }

        if dispatch_launcher_open {
            if !modifiers.control && !modifiers.alt && !modifiers.shift {
                match keystroke.key.as_str() {
                    "enter" => {
                        self.confirm_ticket_dispatch(window, cx);
                        cx.stop_propagation();
                        return;
                    }
                    "escape" => {
                        self.cancel_ticket_dispatch(cx);
                        cx.stop_propagation();
                        return;
                    }
                    _ => {
                        // Prevent stray unmodified keys from typing blindly into the terminal while confirming Dispatch.
                        cx.stop_propagation();
                        return;
                    }
                }
            }
            return;
        }

        let input = TerminalKeyInput {
            key: keystroke.key.clone(),
            key_char: keystroke.key_char.clone(),
            modifiers: to_key_modifiers(modifiers),
        };
        if is_selection_delete_key(&input) && self.try_delete_selected_terminal_text(cx) {
            return;
        }
        self.send_terminal_key_input(&input, cx);
    }

    /// Writes a validated terminal keyboard input to the active Session, clearing selection and refreshing timers (`RULE-027`).
    fn send_terminal_key_input(&mut self, input: &TerminalKeyInput, cx: &mut Context<Self>) {
        let now_ms = self.elapsed_ms();
        self.runtime.set_timestamp_ms(now_ms);
        match self.runtime.send_key_to_active(input) {
            Ok(true) => {
                let cleared_error = self.last_error.take().is_some();
                self.snapshot_dirty = true;
                let cleared_selection = self.terminal_selection.clear();
                let blink_changed = self.reset_cursor_blink_solid(now_ms);
                let cursor_hidden_changed = if self.app_settings.terminal.mouse_hide_while_typing
                    && !self.mouse_hidden_while_typing
                {
                    self.mouse_hidden_while_typing = true;
                    true
                } else {
                    false
                };
                self.sync_terminal_bridge(now_ms);
                self.reschedule_deadline_timer_if_sooner(cx);
                cx.stop_propagation();
                if cleared_error || cleared_selection {
                    cx.notify();
                } else if blink_changed || cursor_hidden_changed {
                    self.notify_panels(PanelDirtyMask::TERMINAL, cx);
                }
            }
            Ok(false) => {}
            Err(err) => {
                self.last_error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    /// Switches focus to the previous or next Session and synchronizes snapshot, repo, and focus state.
    fn switch_session_by_direction(
        &mut self,
        direction: SessionSwitchDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_active = self.runtime.controller().active_session_id();
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        if let Some(target_id) = apply_session_switch_direction(&mut self.runtime, direction) {
            self.finish_session_focus_change(previous_active != Some(target_id), Some(window), cx);
            cx.notify();
        }
    }

    /// Executes cockpit `Cmd+<key>` shortcuts, leaving `Cmd+Ctrl+<key>` untouched for macOS/window-manager bindings; returns `true` if handled.
    fn handle_command_shortcut(
        &mut self,
        key: &str,
        control: bool,
        alt: bool,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if control {
            return false;
        }

        if is_toggle_sidebar_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            self.toggle_sidebar_condensed(window, cx);
            return true;
        }

        if let Some(direction) = resolve_session_switch_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            self.switch_session_by_direction(direction, window, cx);
            return true;
        }

        if resolve_ambient_toggle_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            self.toggle_ambient_sliver(window, cx);
            return true;
        }

        if is_copy_visible_screen_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            let closed_menu = self.terminal_selection.dismiss_context_menu();
            self.copy_visible_or_selected_terminal_text(cx);
            if closed_menu {
                cx.notify();
            }
            return true;
        }

        if is_refresh_all_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            self.refresh_all_and_redraw_terminal(cx);
            return true;
        }

        if let Some(zoom) = resolve_terminal_zoom_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            match zoom {
                TerminalZoomShortcut::ZoomIn => self.zoom_in_terminal_font(Some(window), cx),
                TerminalZoomShortcut::ZoomOut => self.zoom_out_terminal_font(Some(window), cx),
                TerminalZoomShortcut::Reset => self.reset_terminal_font_size(Some(window), cx),
            }
            return true;
        }

        if is_toggle_session_tracker_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            self.toggle_session_tracker(window, cx);
            return true;
        }

        if shift && !alt {
            if key.eq_ignore_ascii_case("t") {
                self.toggle_tickets_panel(window, cx);
                return true;
            }
            if key.eq_ignore_ascii_case("a") {
                self.toggle_artifact_panel(window, cx);
                return true;
            }
        }

        if let Some(shortcut) = resolve_plain_command_shortcut(
            key,
            KeyModifiers {
                control,
                alt,
                shift,
                platform: true,
            },
        ) {
            match shortcut {
                PlainCommandShortcut::NewSession => self.spawn_new_session(window, cx),
                PlainCommandShortcut::ToggleSystemMonitor => {
                    self.toggle_system_monitor(window, cx);
                }
                PlainCommandShortcut::CloseSession => {
                    if let Some(active_id) = self.runtime.controller().active_session_id() {
                        self.close_session_by_id(active_id, cx);
                    }
                }
                PlainCommandShortcut::CyclePanelLayout => {
                    self.cycle_panel_layout_panels(window, cx);
                }
                PlainCommandShortcut::ToggleTicketsKanban => {
                    self.toggle_tickets_kanban(window, cx);
                }
                PlainCommandShortcut::SelectAll => self.select_all_terminal_text(cx),
                PlainCommandShortcut::Copy => {
                    let closed_menu = self.terminal_selection.dismiss_context_menu();
                    self.copy_selected_terminal_text(cx);
                    if closed_menu {
                        cx.notify();
                    }
                }
                PlainCommandShortcut::Cut => self.cut_selected_terminal_text(cx),
                PlainCommandShortcut::Paste => self.paste_clipboard_to_active(cx),
            }
            return true;
        }

        false
    }

    /// Routes discrete line or smooth pixel scroll-wheel events to TUI wheel reporting (`64`/`65`),
    /// `DECSET 1007` (`ALT_SCROLL`) Up/Down arrows on the alternate screen, or local viewport scrollback.
    fn handle_scroll_wheel(&mut self, event: &ScrollWheelEvent, cx: &mut Context<Self>) {
        self.runtime.cancel_pending_prompt_edits();
        let scroll_multiplier = f32::from(clamp_mouse_scroll_multiplier(
            self.app_settings.terminal.mouse_scroll_multiplier,
        ));
        let delta_lines = match event.delta {
            ScrollDelta::Lines(point) => {
                self.scroll_pixel_remainder = 0.0;
                if !point.y.is_finite() {
                    return;
                }
                (point.y * scroll_multiplier).round().clamp(
                    -(MAX_SCROLL_LINES_PER_EVENT as f32),
                    MAX_SCROLL_LINES_PER_EVENT as f32,
                ) as isize
            }
            ScrollDelta::Pixels(point) => {
                let raw_delta_y = f32::from(point.y);
                if !raw_delta_y.is_finite() {
                    return;
                }
                let pixel_scale =
                    scroll_multiplier / f32::from(DEFAULT_MOUSE_SCROLL_MULTIPLIER);
                let delta_y = raw_delta_y * pixel_scale;
                if (delta_y > 0.0 && self.scroll_pixel_remainder < 0.0)
                    || (delta_y < 0.0 && self.scroll_pixel_remainder > 0.0)
                {
                    self.scroll_pixel_remainder = 0.0;
                }
                let line_height_px = self.active_terminal_line_height_px();
                let accumulated = self.scroll_pixel_remainder + delta_y;
                let whole_lines = (accumulated / line_height_px).trunc();
                self.scroll_pixel_remainder = accumulated - (whole_lines * line_height_px);
                whole_lines.clamp(
                    -(MAX_SCROLL_LINES_PER_EVENT as f32),
                    MAX_SCROLL_LINES_PER_EVENT as f32,
                ) as isize
            }
        };

        let Some(inverted_delta) = delta_lines.checked_neg() else {
            return;
        };
        if inverted_delta == 0 {
            return;
        }
        self.clear_hovered_terminal_link(false, cx);

        let mouse_tracking = self.query_active_mouse_tracking(cx);
        if mouse_tracking && !event.modifiers.shift {
            if self.terminal_selection.contains_point(event.position)
                && let Some((surface, surface_x_px, surface_y_px, cell)) =
                    self.cached_snapshot.as_deref().and_then(|snapshot| {
                        self.terminal_selection
                            .mouse_surface_and_position(event.position, snapshot)
                    })
            {
                let wheel_button = if delta_lines > 0 {
                    TerminalMouseButton::ScrollUp
                } else {
                    TerminalMouseButton::ScrollDown
                };
                let steps = delta_lines
                    .unsigned_abs()
                    .min(MAX_MOUSE_WHEEL_STEPS_PER_EVENT);
                let mouse_event = TerminalMouseEvent {
                    action: TerminalMouseAction::Press,
                    button: Some(wheel_button),
                    modifiers: to_key_modifiers(event.modifiers),
                    surface_x_px,
                    surface_y_px,
                    cell,
                    any_button_pressed: false,
                };
                match self
                    .runtime
                    .send_mouse_wheel_to_active(&mouse_event, surface, steps)
                {
                    Ok(true) => {
                        self.last_error = None;
                        self.snapshot_dirty = true;
                        cx.notify();
                    }
                    Ok(false) => {}
                    Err(err) => {
                        self.last_error = Some(err.to_string());
                        cx.notify();
                    }
                }
            }
            return;
        }

        if !mouse_tracking {
            match self.runtime.send_alt_scroll_to_active(delta_lines) {
                Ok(true) => {
                    self.last_error = None;
                    self.snapshot_dirty = true;
                    cx.notify();
                    return;
                }
                Ok(false) => {}
                Err(err) => {
                    self.last_error = Some(err.to_string());
                    cx.notify();
                    return;
                }
            }
        }

        // Positive trackpad/wheel y scrolls up into scrollback, which Ghostty represents as negative delta.
        match self
            .runtime
            .scroll_active_viewport(TerminalScroll::Delta(inverted_delta))
        {
            Ok(()) => {
                self.last_error = None;
                self.snapshot_dirty = true;
                self.terminal_selection.clear();
                self.reschedule_deadline_timer_if_sooner(cx);
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// Renders the center full-height raw Terminal canvas (plus top error banner, floating drop-staging overlay, or empty-state prompt).
    fn render_terminal_panel(&self, is_focused: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.theme_colors;
        let render_config = self.active_terminal_render_config();
        let selection_colors = render_config.resolved_selection_colors(colors);
        let effective_terminal_bg = self.app_settings.terminal.to_vt_config(&colors).default_bg;
        let mouse_hidden_while_typing = self.mouse_hidden_while_typing;
        let ambient_visible = self.ambient_sliver.is_visible();
        let shell_entity = cx.entity().clone();
        let active_session_id = self.runtime.controller().active_session_id();
        let has_active_session = active_session_id.is_some();
        let hovered_link = (!self.has_open_overlay(active_session_id))
            .then(|| self.hovered_terminal_link.clone())
            .flatten();
        let hovered_link_for_paint = hovered_link.clone();
        let hovered_link_active = hovered_link.is_some();
        let active_drop_hosts: Vec<&str> = self
            .in_flight_remote_drops
            .values()
            .map(String::as_str)
            .collect();
        let drop_status_banner = format_staging_status_banner(&active_drop_hosts);

        let shaped_row_cache = Rc::clone(&self.shaped_row_cache);
        let terminal_surface = canvas(
            move |bounds, window, cx| {
                shell_entity.update(cx, |shell, cx| {
                    let cell_width = shell.cached_or_measure_cell_width(window);
                    let (session_id, snapshot, selection) =
                        shell.resize_and_snapshot(bounds, f32::from(cell_width), cx);
                    (cell_width, session_id, snapshot, selection)
                })
            },
            move |bounds, (cell_width, session_id, snapshot, selection), window, cx| {
                if let Some(snapshot) = snapshot {
                    let mut fallback_cache = ShapedRowCache::new();
                    let mut borrowed_cache = shaped_row_cache.try_borrow_mut().ok();
                    let active_cache = borrowed_cache.as_deref_mut().unwrap_or(&mut fallback_cache);
                    paint_terminal_snapshot(
                        bounds,
                        session_id,
                        &snapshot,
                        colors,
                        &render_config,
                        cell_width,
                        is_focused,
                        selection.map(|active| (active, selection_colors)),
                        hovered_link_for_paint.as_ref(),
                        active_cache,
                        window,
                        cx,
                    );
                }
            },
        )
        .size_full();

        div()
            .id("center-terminal-panel")
            .relative()
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(effective_terminal_bg))
            .border_2()
            .border_color(rgb(effective_terminal_bg))
            .overflow_hidden()
            .can_drop(move |dragged, _window, _cx| {
                has_active_session
                    && dragged
                        .downcast_ref::<ExternalPaths>()
                        .is_some_and(|paths| !paths.paths().is_empty())
            })
            .drag_over::<ExternalPaths>(move |style, _paths, _window, _cx| {
                style.border_color(rgb(colors.border_accent))
            })
            .on_drop(cx.listener(Self::handle_terminal_file_drop))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, window, cx| {
                    shell.focus_handle.focus(window);
                    shell.terminal_selection.dismiss_context_menu();
                    shell.ambient_sliver.set_picker_open(false);
                    shell.sidebar_rename = None;
                    shell.sidebar_context_menu = None;
                    cx.notify();
                }),
            )
            .on_scroll_wheel(cx.listener(|shell, event, _window, cx| {
                shell.handle_scroll_wheel(event, cx);
            }))
            .child(if has_active_session {
                div()
                    .id("terminal-surface-wrapper")
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .when(ambient_visible, |el| {
                        el.pt(px(AMBIENT_TERMINAL_TOP_INSET_PX))
                    })
                    .cursor(if mouse_hidden_while_typing {
                        CursorStyle::None
                    } else if hovered_link_active {
                        CursorStyle::PointingHand
                    } else {
                        CursorStyle::IBeam
                    })
                    .on_hover(cx.listener(|shell, hovered: &bool, _window, cx| {
                        if !*hovered {
                            shell.clear_hovered_terminal_link(true, cx);
                        }
                    }))
                    .on_mouse_move(cx.listener(Self::handle_terminal_mouse_move))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(Self::handle_terminal_mouse_down),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(Self::handle_terminal_middle_click),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(Self::handle_terminal_right_click),
                    )
                    .child(terminal_surface)
            } else {
                div()
                    .id("terminal-empty-placeholder")
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(rgb(colors.text_secondary))
                    .child("Press ⌘N to start a local interactive Terminal Session.")
            })
            .when_some(hovered_link, |el, link| {
                el.child(
                    div()
                        .absolute()
                        .bottom_2()
                        .left_2()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(colors.bg_panel))
                        .border_1()
                        .border_color(rgb(colors.border_accent))
                        .shadow_md()
                        .max_w(px(TERMINAL_LINK_PREVIEW_MAX_WIDTH_PX))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .text_color(rgb(colors.text_primary))
                        .child(format!("⌘ Click · {}", link.url)),
                )
            })
            .when_some(drop_status_banner, |el, status_msg| {
                el.child(
                    div()
                        .id("terminal-file-drop-status")
                        .absolute()
                        .top_2()
                        .right_3()
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(colors.bg_surface_active))
                        .border_1()
                        .border_color(rgb(colors.border_accent))
                        .shadow_md()
                        .text_xs()
                        .text_color(rgb(colors.text_primary))
                        .child(status_msg),
                )
            })
    }
    /// Renders a clickable terminal context-menu action row that executes `on_click`, dismisses the menu, and notifies GPUI.
    fn render_terminal_context_menu_action(
        &self,
        id: &'static str,
        label: &'static str,
        shortcut_hint: Option<&'static str>,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = self.theme_colors;
        div()
            .id(id)
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .text_xs()
            .text_color(rgb(colors.text_primary))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, _, _window, cx| {
                    cx.stop_propagation();
                    on_click(shell, cx);
                    shell.terminal_selection.dismiss_context_menu();
                    cx.notify();
                }),
            )
            .child(label)
            .when_some(shortcut_hint, |el, hint| {
                el.child(div().text_color(rgb(colors.text_muted)).child(hint))
            })
            .into_any_element()
    }

    /// Renders a muted, non-interactive terminal context-menu row explaining an unavailable capability.
    fn render_terminal_context_menu_disabled(
        &self,
        id: &'static str,
        label: &'static str,
        hint: &'static str,
    ) -> AnyElement {
        let colors = self.theme_colors;
        div()
            .id(id)
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .text_xs()
            .text_color(rgb(colors.text_muted))
            .child(label)
            .child(div().text_color(rgb(colors.text_muted)).child(hint))
            .into_any_element()
    }

    /// Renders a smart-copy menu row that moves the payload out of the open context menu on click without per-frame clones.
    fn render_terminal_context_menu_copy_from_state(
        &self,
        id: &'static str,
        label: &'static str,
        extract: fn(TerminalContextMenuState) -> Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_terminal_context_menu_action(
            id,
            label,
            None,
            move |shell, cx| {
                if let Some(menu) = shell.terminal_selection.take_context_menu()
                    && let Some(text) = extract(menu)
                {
                    shell.copy_text_to_clipboard(text, cx);
                }
            },
            cx,
        )
    }

    /// Renders the dynamically sized, viewport-clamped terminal right-click smart-copy context menu.
    fn render_terminal_context_menu(
        &self,
        menu: &TerminalContextMenuState,
        viewport_size: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        /// Horizontal divider separating smart-copy actions from Paste.
        const SMART_CONTEXT_MENU_DIVIDER_COUNT: usize = 1;

        let colors = self.theme_colors;
        let has_selection = self.selected_terminal_text().is_some();

        let mut copy_rows: Vec<AnyElement> = Vec::new();
        if has_selection {
            copy_rows.push(self.render_terminal_context_menu_action(
                "terminal-context-copy",
                "Copy",
                Some("⌘C"),
                |shell, cx| shell.copy_selected_terminal_text(cx),
                cx,
            ));
        }
        match &menu.target {
            Some(SmartCopyTarget::Url(url)) => {
                copy_rows.push(self.render_terminal_context_menu_copy_from_state(
                    "terminal-context-copy-url",
                    "Copy URL",
                    |state| match state.target {
                        Some(SmartCopyTarget::Url(uri)) => Some(uri),
                        _ => None,
                    },
                    cx,
                ));
                if is_safe_openable_url(url) {
                    copy_rows.push(self.render_terminal_context_menu_action(
                        "terminal-context-open-url",
                        "Open URL",
                        Some("⌘Click"),
                        |shell, cx| {
                            if let Some(state) = shell.terminal_selection.take_context_menu()
                                && let Some(SmartCopyTarget::Url(uri)) = state.target
                                && is_safe_openable_url(&uri)
                            {
                                shell.last_error = None;
                                cx.open_url(&uri);
                            }
                        },
                        cx,
                    ));
                }
            }
            Some(SmartCopyTarget::Path(_)) => {
                copy_rows.push(self.render_terminal_context_menu_copy_from_state(
                    "terminal-context-copy-path",
                    "Copy Path",
                    |state| match state.target {
                        Some(SmartCopyTarget::Path(path)) => Some(path),
                        _ => None,
                    },
                    cx,
                ));
            }
            None => {}
        }
        let can_open_html_in_browser = match &menu.target {
            Some(SmartCopyTarget::Url(url)) => file_url_to_html_path(url).is_some(),
            Some(SmartCopyTarget::Path(path)) => normalize_html_artifact_path(path).is_some(),
            None => false,
        };
        if can_open_html_in_browser {
            copy_rows.push(self.render_terminal_context_menu_action(
                "terminal-context-open-in-browser",
                "Open in Browser",
                None,
                |shell, cx| {
                    if let Some(state) = shell.terminal_selection.take_context_menu()
                        && let Some(target) = state.target
                    {
                        shell.open_smart_target_in_browser(target, cx);
                    }
                },
                cx,
            ));
        }
        if menu.word.is_some() {
            copy_rows.push(self.render_terminal_context_menu_copy_from_state(
                "terminal-context-copy-word",
                "Copy Word",
                |state| state.word,
                cx,
            ));
        }
        if menu.line.is_some() {
            copy_rows.push(self.render_terminal_context_menu_copy_from_state(
                "terminal-context-copy-line",
                "Copy Line",
                |state| state.line,
                cx,
            ));
        }
        copy_rows.push(if menu.output_block.is_some() {
            self.render_terminal_context_menu_copy_from_state(
                "terminal-context-copy-output",
                "Copy Last Output",
                |state| state.output_block,
                cx,
            )
        } else {
            self.render_terminal_context_menu_disabled(
                "terminal-context-copy-output",
                "Copy Last Output",
                "(requires OSC 133)",
            )
        });
        copy_rows.push(self.render_terminal_context_menu_action(
            "terminal-context-copy-visible",
            "Copy Visible Screen",
            Some("⌘⇧C"),
            |shell, cx| shell.copy_visible_terminal_text(cx),
            cx,
        ));

        let paste_row = self.render_terminal_context_menu_action(
            "terminal-context-paste",
            "Paste",
            Some("⌘V"),
            |shell, cx| shell.paste_clipboard_to_active(cx),
            cx,
        );

        let total_items = copy_rows.len().saturating_add(1);
        let menu_height =
            estimate_terminal_context_menu_height(total_items, SMART_CONTEXT_MENU_DIVIDER_COUNT);
        let (menu_x, menu_y) = clamp_menu_origin(
            f32::from(menu.position.x),
            f32::from(menu.position.y),
            TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX,
            menu_height,
            f32::from(viewport_size.width),
            f32::from(viewport_size.height),
        );

        div()
            .id("terminal-context-menu")
            .occlude()
            .absolute()
            .left(px(menu_x))
            .top(px(menu_y))
            .w(px(TERMINAL_SMART_CONTEXT_MENU_WIDTH_PX))
            .py_1()
            .rounded_md()
            .bg(rgb(colors.bg_panel))
            .border_1()
            .border_color(rgb(colors.border_subtle))
            .shadow_md()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Middle, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_, _, cx| {
                cx.stop_propagation();
            })
            .children(copy_rows)
            .child(div().h_px().my_1().bg(rgb(colors.border_subtle)))
            .child(paste_row)
    }

    /// Renders the floating right-click context menu for Sidebar background, Folder headers, or Session rows.
    fn render_sidebar_context_menu(
        &self,
        target: SidebarContextMenuTarget,
        click_position: Point<Pixels>,
        viewport_size: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = self.theme_colors;
        let default_agent = self.tickets.resolved_default_agent();
        let entries = build_sidebar_context_menu_entries(
            &target,
            self.runtime.controller(),
            &self.tickets.config.agents,
            &default_agent,
            &self.tickets.installed_agents,
        );
        let menu_height_px = estimate_sidebar_context_menu_height(&entries);
        let (menu_x, menu_y) = clamp_menu_origin(
            f32::from(click_position.x),
            f32::from(click_position.y),
            SIDEBAR_CONTEXT_MENU_WIDTH_PX,
            menu_height_px,
            f32::from(viewport_size.width),
            f32::from(viewport_size.height),
        );
        let anchor_y_px = f32::from(click_position.y);

        let mut menu = div()
            .id("sidebar-context-menu")
            .occlude()
            .absolute()
            .left(px(menu_x))
            .top(px(menu_y))
            .w(px(SIDEBAR_CONTEXT_MENU_WIDTH_PX))
            .py_1()
            .rounded_md()
            .bg(rgb(colors.bg_panel))
            .border_1()
            .border_color(rgb(colors.border_subtle))
            .shadow_md()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Middle, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_, _, cx| {
                cx.stop_propagation();
            });

        for (entry_index, entry) in entries.into_iter().enumerate() {
            match entry {
                SidebarContextMenuEntry::Divider => {
                    menu = menu.child(div().h_px().my_1().bg(rgb(colors.border_subtle)));
                }
                SidebarContextMenuEntry::Action {
                    id,
                    label,
                    destructive,
                    action,
                } => {
                    let text_color = if destructive {
                        colors.status_error
                    } else {
                        colors.text_primary
                    };
                    let element_id = gpui::SharedString::from(format!("{id}-{entry_index}"));
                    menu = menu.child(
                        div()
                            .id(element_id)
                            .px_3()
                            .py_1()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .text_color(rgb(text_color))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |shell, _, window, cx| {
                                    cx.stop_propagation();
                                    shell.sidebar_context_menu = None;
                                    match &action {
                                        SidebarContextMenuAction::CreateSession => {
                                            shell.spawn_new_session_on_active_or_default_host(
                                                window, cx,
                                            );
                                        }
                                        SidebarContextMenuAction::CreateAgent {
                                            profile_id,
                                            folder_id,
                                        } => {
                                            shell.spawn_new_agent_session(
                                                profile_id,
                                                folder_id.as_deref(),
                                                window,
                                                cx,
                                            );
                                        }
                                        SidebarContextMenuAction::CreateFolder => {
                                            shell.create_folder_and_start_rename(window, cx);
                                        }
                                        SidebarContextMenuAction::CreateSessionInFolder(
                                            folder_id,
                                        ) => {
                                            shell
                                                .spawn_new_session_in_folder(folder_id, window, cx);
                                        }
                                        SidebarContextMenuAction::RenameFolder(folder_id) => {
                                            shell.start_folder_rename(folder_id, window, cx);
                                        }
                                        SidebarContextMenuAction::ToggleFolderCollapsed(
                                            folder_id,
                                        ) => {
                                            shell.toggle_folder_collapsed(folder_id, cx);
                                        }
                                        SidebarContextMenuAction::UngroupFolder(folder_id) => {
                                            shell.ungroup_folder(folder_id, cx);
                                        }
                                        SidebarContextMenuAction::RenameSession(session_id) => {
                                            shell.start_session_rename(*session_id, window, cx);
                                        }
                                        SidebarContextMenuAction::ChangeCharacter(session_id) => {
                                            shell.toggle_buddy_character_picker(
                                                *session_id,
                                                anchor_y_px,
                                                window,
                                                cx,
                                            );
                                        }
                                        SidebarContextMenuAction::CreateFolderWithSession(
                                            session_id,
                                        ) => {
                                            shell.create_folder_with_session_and_start_rename(
                                                *session_id,
                                                window,
                                                cx,
                                            );
                                        }
                                        SidebarContextMenuAction::MoveSessionToFolder(
                                            session_id,
                                            folder_id,
                                        ) => {
                                            shell.move_session_to_folder(
                                                *session_id,
                                                folder_id.as_deref(),
                                                cx,
                                            );
                                        }
                                        SidebarContextMenuAction::CloseSession(session_id) => {
                                            shell.close_session_by_id(*session_id, cx);
                                        }
                                    }
                                }),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(label),
                            ),
                    );
                }
            }
        }

        menu
    }

    /// Routes keyboard input while the Session close confirmation dialog is open, blocking leaks to the terminal behind it.
    fn handle_close_session_confirm_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(modal) = self.close_confirm_modal.as_ref()
            && self
                .runtime
                .controller()
                .session(modal.session_id)
                .is_none()
        {
            self.cancel_close_session_confirm(window, cx);
            return;
        }
        let modifiers = to_key_modifiers(event.keystroke.modifiers);
        let action = resolve_close_session_confirm_key(event.keystroke.key.as_str(), modifiers);
        match action {
            CloseSessionConfirmKeyAction::PassThrough => {}
            CloseSessionConfirmKeyAction::Consume => {
                cx.stop_propagation();
            }
            CloseSessionConfirmKeyAction::Cancel => {
                cx.stop_propagation();
                self.cancel_close_session_confirm(window, cx);
            }
            CloseSessionConfirmKeyAction::Confirm => {
                cx.stop_propagation();
                self.confirm_close_session_modal(window, cx);
            }
        }
    }

    /// Returns `true` while any full-window modal overlay is open and native `WKWebView`s must stay occluded.
    pub(crate) fn has_open_modal_overlay(&self) -> bool {
        self.command_palette.is_some()
            || self.session_tracker.is_some()
            || self.system_monitor.is_some()
            || self.kanban_modal.is_visible()
            || self.ticket_detail_modal.is_visible()
            || self.close_confirm_modal.is_some()
    }

    /// Pauses the native ambient bar and hides/restores the docked Artifact `WKWebView`
    /// non-destructively whenever a full-window modal overlay opens or closes (`RULE-027`).
    pub(crate) fn sync_modal_webview_occlusion(&mut self) {
        let occluded = self.has_open_modal_overlay();
        if self.ambient_sliver.is_occluded() != occluded {
            self.ambient_sliver.set_occluded(occluded);
        }
        let artifact_visible = !occluded
            && self.active_context_override.is_none()
            && self
                .runtime
                .controller()
                .is_panel_visible(PanelSlot::Artifact);
        if self.artifact_panel.is_visible() != artifact_visible {
            self.artifact_panel.set_visible(artifact_visible);
        }
        if !self.can_show_artifact_hover_preview() {
            self.dismiss_artifact_hover_preview_internal();
        }
    }

    /// GPUI action handler toggling the 4-column Tickets Kanban board pop-up modal (`Cmd+M` / `Cmd+Shift+K` / menu).
    fn handle_toggle_tickets_kanban(
        &mut self,
        _: &ToggleTicketsKanban,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_tickets_kanban(window, cx);
    }

    /// GPUI action handler toggling the multi-Host System Monitor modal (`Cmd+S` / menu).
    fn handle_toggle_system_monitor(
        &mut self,
        _: &ToggleSystemMonitor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_system_monitor(window, cx);
    }

    /// Toggles the multi-Host System Monitor modal open or closed (`Cmd+S`).
    pub(crate) fn toggle_system_monitor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_confirm_modal.is_some() {
            return;
        }
        if self.system_monitor.is_some() {
            self.close_system_monitor(window, cx);
        } else {
            self.open_system_monitor_headless(cx);
            self.focus_handle.focus(window);
            cx.notify();
        }
    }

    /// Opens the System Monitor modal targeting the active Session's Host (or local Host) and starts background E-core polling.
    pub(crate) fn open_system_monitor_headless(&mut self, cx: &mut Context<Self>) {
        self.runtime.cancel_pending_prompt_edits();
        self.close_full_window_modals_immediately(cx);
        self.dismiss_transient_overlays();
        self.terminal_selection.end_interaction();
        if self.right_drawer_resize.end_drag() {
            self.artifact_panel.invalidate_bounds();
        }
        let controller = self.runtime.controller();
        let initial_host_id = controller
            .active_session_id()
            .and_then(|id| controller.session(id))
            .map(|session| session.host_id.clone())
            .unwrap_or_else(|| self.runtime.local_host_id().clone());
        let mut monitor = SystemMonitorState::new(initial_host_id.clone());
        if let Some(cached) = self.last_system_metrics_by_host.get(&initial_host_id) {
            monitor.apply_snapshot(cached.clone());
        }
        self.system_monitor = Some(monitor);
        self.sync_modal_webview_occlusion();
        self.reschedule_deadline_timer(cx);
        self.restart_system_monitor_poll_task(cx);
        cx.notify();
    }

    /// Closes the System Monitor modal, stops background polling immediately (0 Hz), and restores terminal focus.
    pub(crate) fn close_system_monitor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_system_monitor_state(cx);
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Clears `system_monitor` and stops its background polling loop immediately (0 Hz), returning `true` if open (`RULE-027`).
    fn clear_system_monitor_state(&mut self) -> bool {
        let was_open = self.system_monitor.take().is_some();
        self.system_monitor_poll_task = None;
        self.system_monitor_generation = self.system_monitor_generation.wrapping_add(1);
        was_open
    }

    /// Clears `system_monitor` state and cancels its background polling task without requiring a `Window`.
    fn close_system_monitor_state(&mut self, cx: &mut Context<Self>) {
        if self.clear_system_monitor_state() {
            self.sync_modal_webview_occlusion();
            self.reschedule_deadline_timer(cx);
        }
    }

    /// Switches the open System Monitor modal to `host_id` and immediately polls that Host's live metrics.
    pub(crate) fn select_system_monitor_host(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        let Some(monitor) = self.system_monitor.as_mut() else {
            return;
        };
        if !monitor.select_host(host_id) {
            return;
        }
        self.restart_system_monitor_poll_task(cx);
        cx.notify();
    }

    /// Builds a `MetricsHostTarget` for `host_id` from registered local and remote SSH Hosts.
    fn build_metrics_host_target(&self, host_id: &HostId) -> Option<MetricsHostTarget> {
        let host = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .find(|candidate| &candidate.id == host_id)?;
        match &host.kind {
            HostKind::Local => Some(MetricsHostTarget::Local {
                host_id: host.id.clone(),
            }),
            HostKind::RemoteSsh { alias } => Some(MetricsHostTarget::RemoteSsh {
                host_id: host.id.clone(),
                ssh_alias: alias.clone(),
                remote_config: self
                    .remote_host_configs
                    .get(&host.id)
                    .cloned()
                    .map(Box::new),
            }),
        }
    }

    /// Starts (or replaces) the 1 Hz background `Utility`-QoS metrics polling loop strictly while the modal is open.
    fn restart_system_monitor_poll_task(&mut self, cx: &mut Context<Self>) {
        self.system_monitor_generation = self.system_monitor_generation.wrapping_add(1);
        self.system_monitor_poll_task = None;
        if self.sim_mode {
            #[cfg(any(test, feature = "sim-harness"))]
            if let Some(monitor) = self.system_monitor.as_mut() {
                let selected_host_id = monitor.selected_host_id().clone();
                if let Some(snapshot) = self.sim_system_metrics.get(&selected_host_id).cloned() {
                    monitor.apply_snapshot(snapshot);
                }
            }
            return;
        }
        let Some(monitor) = self.system_monitor.as_ref() else {
            return;
        };
        let generation = self.system_monitor_generation;
        let selected_host_id = monitor.selected_host_id().clone();
        let Some(target) = self.build_metrics_host_target(&selected_host_id) else {
            return;
        };
        let initial_prev_ticks = monitor.last_cpu_ticks(target.host_id()).or_else(|| {
            self.last_system_metrics_by_host
                .get(target.host_id())
                .and_then(|snap| snap.raw_cpu_ticks.clone())
        });
        let usage_override = self.bridges_config.usage_tsv_path.clone();
        self.system_monitor_poll_task = Some(cx.spawn(async move |this, cx| {
            let mut prev_ticks = initial_prev_ticks;
            loop {
                let target_for_poll = target.clone();
                let ticks_for_poll = prev_ticks.clone();
                let override_for_poll = usage_override.clone();
                let result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                    collect_metrics_for_host_with_override(
                        &target_for_poll,
                        ticks_for_poll.as_ref(),
                        override_for_poll.as_deref(),
                    )
                })
                .await;

                let keep_polling = this.update(cx, |shell, cx| {
                    if shell.system_monitor_generation != generation {
                        return false;
                    }
                    let Some(monitor) = shell.system_monitor.as_mut() else {
                        return false;
                    };
                    match result {
                        Ok(snapshot) => {
                            prev_ticks = snapshot.raw_cpu_ticks.clone();
                            if shell.bridges_config.usage_pill_enabled {
                                shell.status_bar_usage_by_host.insert(
                                    snapshot.host_id.clone(),
                                    CachedHostUsage::from_collected(
                                        snapshot.agent_usage.clone(),
                                        snapshot.collected_at_epoch_secs,
                                        Instant::now(),
                                    ),
                                );
                            }
                            shell
                                .last_system_metrics_by_host
                                .insert(snapshot.host_id.clone(), snapshot.clone());
                            monitor.apply_snapshot(snapshot);
                        }
                        Err(err) => {
                            monitor.apply_error(target.host_id().clone(), err.to_string());
                        }
                    }
                    cx.notify();
                    true
                });
                if !matches!(keep_polling, Ok(true)) {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(SYSTEM_MONITOR_POLL_INTERVAL_MS))
                    .await;
            }
        }));
    }

    /// Handles keyboard capture while the System Monitor modal is open (`Esc`/`⌘S` close, `Tab`/`←→` switch Host).
    fn handle_system_monitor_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let modifiers = to_key_modifiers(event.keystroke.modifiers);
        let action = resolve_system_monitor_key_action(key, modifiers);
        match action {
            SystemMonitorKeyAction::PassThroughQuit => {}
            SystemMonitorKeyAction::Close => {
                cx.stop_propagation();
                self.close_system_monitor(window, cx);
            }
            SystemMonitorKeyAction::RefreshAll => {
                cx.stop_propagation();
                self.refresh_all_and_redraw_terminal(cx);
            }
            SystemMonitorKeyAction::NextHost | SystemMonitorKeyAction::PrevHost => {
                cx.stop_propagation();
                let forward = matches!(action, SystemMonitorKeyAction::NextHost);
                let host_ids: Vec<HostId> = self
                    .runtime
                    .controller()
                    .hosts()
                    .iter()
                    .map(|host| host.id.clone())
                    .collect();
                if let Some(monitor) = self.system_monitor.as_mut()
                    && monitor.cycle_host(&host_ids, forward)
                {
                    self.restart_system_monitor_poll_task(cx);
                    cx.notify();
                }
            }
            SystemMonitorKeyAction::Consume => {
                cx.stop_propagation();
            }
        }
    }

    /// Toggles the Tickets Kanban board modal open or smoothly zooms it back down into the Tickets drawer.
    pub(crate) fn toggle_tickets_kanban(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_confirm_modal.is_some() {
            return;
        }
        if self.kanban_modal.is_interactive() {
            self.close_tickets_kanban(window, cx);
        } else {
            self.open_tickets_kanban(window, cx);
        }
    }

    /// Shared state transition opening the 4-column Tickets Kanban board modal (`RULE-027`).
    fn open_tickets_kanban_inner(&mut self, cx: &mut Context<Self>) {
        self.runtime.cancel_pending_prompt_edits();
        self.clear_system_monitor_state();
        self.command_palette = None;
        self.session_tracker = None;
        self.close_confirm_modal = None;
        self.ticket_detail_modal.close_immediately();
        self.dismiss_transient_overlays();
        self.terminal_selection.end_interaction();
        if self.right_drawer_resize.end_drag() {
            self.artifact_panel.invalidate_bounds();
        }
        let now_ms = self.elapsed_ms();
        self.kanban_modal.start_open(now_ms);
        if !self.window_is_active {
            self.kanban_modal.snap_on_blur();
        }
        self.sync_modal_webview_occlusion();
        self.maybe_auto_refresh_stale_tickets(cx);
        self.reschedule_deadline_timer(cx);
    }

    /// Smoothly zooms the 4-column Tickets Kanban board out from the Tickets drawer, pausing the ambient bar and occluding the Artifact `WKWebView`.
    pub(crate) fn open_tickets_kanban(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_tickets_kanban_inner(cx);
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Smoothly zooms the Tickets Kanban board back down toward the Tickets drawer, keeping native `WKWebView`s occluded until `Closed`.
    pub(crate) fn close_tickets_kanban(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.kanban_modal.is_visible() {
            return;
        }
        self.tickets.cancel_dispatch();
        self.tickets.dismiss_runbook_popover();
        let now_ms = self.elapsed_ms();
        if self.ticket_detail_modal.is_visible() {
            self.ticket_detail_modal.close(now_ms);
            if !self.window_is_active {
                self.ticket_detail_modal.snap_on_blur();
            }
        }
        self.kanban_modal.start_close(now_ms);
        if !self.window_is_active {
            self.kanban_modal.snap_on_blur();
        }
        self.sync_modal_webview_occlusion();
        self.reschedule_deadline_timer(cx);
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Shared state transition opening the Ticket Detail modal for `record` (`RULE-027`).
    fn open_ticket_detail_inner(&mut self, record: TicketRecord, cx: &mut Context<Self>) {
        self.runtime.cancel_pending_prompt_edits();
        self.clear_system_monitor_state();
        self.command_palette = None;
        self.session_tracker = None;
        self.close_confirm_modal = None;
        self.dismiss_transient_overlays();
        self.terminal_selection.end_interaction();
        if self.right_drawer_resize.end_drag() {
            self.artifact_panel.invalidate_bounds();
        }
        let now_ms = self.elapsed_ms();
        self.ticket_detail_modal.open(record, now_ms);
        if !self.window_is_active {
            self.ticket_detail_modal.snap_on_blur();
        }
        self.sync_modal_webview_occlusion();
        self.reschedule_deadline_timer(cx);
    }

    /// Smoothly zooms forward the Ticket Detail modal for `record` above Kanban (or from the Right Drawer) while occluding native `WKWebView`s.
    pub(crate) fn open_ticket_detail(
        &mut self,
        record: TicketRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_ticket_detail_inner(record, cx);
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Smoothly zooms the Ticket Detail modal closed without dismissing the Kanban board behind it.
    pub(crate) fn close_ticket_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ticket_detail_modal.is_visible() {
            return;
        }
        self.tickets.dismiss_runbook_popover();
        let now_ms = self.elapsed_ms();
        self.ticket_detail_modal.close(now_ms);
        if !self.window_is_active {
            self.ticket_detail_modal.snap_on_blur();
        }
        self.sync_modal_webview_occlusion();
        self.reschedule_deadline_timer(cx);
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Toggles the anchored runbook step-progress popover for `ticket_id` when it resolves to a Ticket with a `runbook:*` label.
    pub(crate) fn toggle_runbook_popover_by_id(
        &mut self,
        ticket_id: &TicketId,
        anchor_x_px: f32,
        anchor_y_px: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(record) = self
            .tickets
            .records
            .iter()
            .find(|candidate| &candidate.id == ticket_id)
            .or_else(|| {
                self.ticket_detail_modal
                    .resolve_record(&self.tickets.records)
                    .filter(|candidate| &candidate.id == ticket_id)
            })
            .cloned()
        else {
            return;
        };
        self.sidebar_rename = None;
        self.sidebar_drag = None;
        self.sidebar_context_menu = None;
        self.buddy_picker = None;
        self.ambient_sliver.set_picker_open(false);
        self.terminal_selection.dismiss_context_menu();
        self.tickets
            .toggle_runbook_popover(&record, anchor_x_px, anchor_y_px);
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Dismisses any open runbook step-progress popover without closing underlying Ticket modals.
    pub(crate) fn dismiss_runbook_popover(&mut self, cx: &mut Context<Self>) {
        if self.tickets.dismiss_runbook_popover() {
            cx.notify();
        }
    }

    /// Focuses the live Session linked to `ticket_id` and smoothly closes Ticket Detail and Kanban modals.
    pub(crate) fn focus_ticket_from_detail(
        &mut self,
        ticket_id: &TicketId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_ticket_by_id(ticket_id, window, cx);
        self.close_ticket_detail(window, cx);
        self.close_tickets_kanban(window, cx);
    }

    /// Focuses the live Session linked to `ticket_id` and smoothly zooms the Tickets Kanban board back down.
    pub(crate) fn focus_ticket_from_kanban(
        &mut self,
        ticket_id: &TicketId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_ticket_by_id(ticket_id, window, cx);
        self.close_tickets_kanban(window, cx);
    }

    /// Opens a validated `http://` or `https://` GitHub Ticket URL in the default macOS browser (`PROG-064`).
    pub(crate) fn open_safe_ticket_url(&self, url: &str, cx: &mut Context<Self>) {
        if is_safe_openable_url(url) {
            cx.open_url(url);
        }
    }

    /// Handles keyboard input while Ticket Detail and/or Tickets Kanban modals are open, keeping keys from leaking into the terminal behind them.
    fn handle_tickets_modal_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let modifiers = to_key_modifiers(keystroke.modifiers);

        if modifiers.platform {
            if should_pass_through_kanban_platform_key(keystroke.key.as_str(), modifiers) {
                return;
            }
            if is_toggle_tickets_kanban_shortcut(keystroke.key.as_str(), modifiers) {
                self.toggle_tickets_kanban(window, cx);
                cx.stop_propagation();
                return;
            }
            if is_refresh_all_shortcut(keystroke.key.as_str(), modifiers) {
                self.refresh_all_and_redraw_terminal(cx);
                cx.stop_propagation();
                return;
            }
            cx.stop_propagation();
            return;
        }

        if !modifiers.control && !modifiers.alt && !modifiers.shift {
            match keystroke.key.as_str() {
                "escape" => {
                    match resolve_tickets_modal_escape_action(
                        self.tickets.has_open_runbook_popover(),
                        self.ticket_detail_modal.is_interactive(),
                        self.tickets.has_open_dispatch_launcher(),
                        self.kanban_modal.is_interactive(),
                    ) {
                        TicketsModalEscapeAction::CloseRunbookPopover => {
                            self.dismiss_runbook_popover(cx);
                        }
                        TicketsModalEscapeAction::CloseDetail => {
                            self.close_ticket_detail(window, cx);
                        }
                        TicketsModalEscapeAction::CancelDispatchLauncher => {
                            self.cancel_ticket_dispatch(cx);
                        }
                        TicketsModalEscapeAction::CloseBoard => {
                            self.close_tickets_kanban(window, cx);
                        }
                        TicketsModalEscapeAction::Ignore => {}
                    }
                    cx.stop_propagation();
                    return;
                }
                "enter"
                    if !self.tickets.has_open_runbook_popover()
                        && !self.ticket_detail_modal.is_interactive()
                        && self.tickets.has_open_dispatch_launcher() =>
                {
                    self.confirm_ticket_dispatch(window, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        cx.stop_propagation();
    }

    /// GPUI action handler toggling the Cmd+K fuzzy search & command palette (`Cmd+K` / menu).
    fn handle_toggle_command_palette(
        &mut self,
        _: &ToggleCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_command_palette(window, cx);
    }

    /// Opens the Cmd+K Command Palette if closed, or dismisses it cleanly and restores terminal focus if open.
    pub(crate) fn toggle_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_confirm_modal.is_some() {
            return;
        }
        if self.command_palette.is_some() {
            self.close_command_palette(window, cx);
        } else {
            self.open_command_palette(window, cx);
        }
    }

    /// Dismisses competing full-window modals, transient popovers, terminal selection drags, and right-drawer drags
    /// before opening `Cmd+K` or `Cmd+Shift+S`, returning `true` when Kanban or Ticket Detail was closed (`RULE-027`).
    fn prepare_for_full_window_modal(&mut self) -> bool {
        self.runtime.cancel_pending_prompt_edits();
        self.clear_system_monitor_state();
        self.close_confirm_modal = None;
        let closed_kanban = self.kanban_modal.is_visible() || self.ticket_detail_modal.is_visible();
        if self.kanban_modal.is_visible() {
            self.kanban_modal = ZoomModalState::Closed;
            if !self
                .runtime
                .controller()
                .is_panel_visible(PanelSlot::Tickets)
            {
                self.tickets.cancel_dispatch();
            }
        }
        self.ticket_detail_modal.close_immediately();
        self.dismiss_transient_overlays();
        self.terminal_selection.end_interaction();
        if self.right_drawer_resize.end_drag() {
            self.artifact_panel.invalidate_bounds();
        }
        closed_kanban
    }

    /// Shared state transition opening the Cmd+K Command Palette with an optional prefilled query (`RULE-027`).
    fn open_command_palette_inner(
        &mut self,
        initial_query: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.session_tracker = None;
        let closed_kanban = self.prepare_for_full_window_modal();

        let static_items = self.build_command_palette_static_items();
        let file_target = self.resolve_active_file_index_target();
        let (
            initial_files,
            file_target_key,
            file_target_label,
            files_loading,
            files_truncated,
            should_fetch,
        ) = match &file_target {
            Some(target) => {
                let label = format_workspace_target_label(target);
                let cache_key = (target.host_id.clone(), target.root_dir.clone());
                let already_in_flight = self.file_index_task.is_some()
                    && self.in_flight_file_index_key.as_ref() == Some(&cache_key);
                let (status, cached) = self.file_index_cache.lookup(&cache_key, Instant::now());
                match status {
                    FileCacheStatus::Fresh => {
                        let (items, truncated) = cached
                            .map(|index| (build_file_palette_items(target, index), index.truncated))
                            .unwrap_or_else(|| (Vec::new(), false));
                        (
                            items,
                            Some(cache_key),
                            Some(label),
                            already_in_flight,
                            truncated,
                            false,
                        )
                    }
                    FileCacheStatus::Stale => {
                        let (items, truncated) = cached
                            .map(|index| (build_file_palette_items(target, index), index.truncated))
                            .unwrap_or_else(|| (Vec::new(), false));
                        (
                            items,
                            Some(cache_key),
                            Some(label),
                            true,
                            truncated,
                            !already_in_flight,
                        )
                    }
                    FileCacheStatus::Miss => (
                        Vec::new(),
                        Some(cache_key),
                        Some(label),
                        true,
                        false,
                        !already_in_flight,
                    ),
                }
            }
            None => (Vec::new(), None, None, false, false, false),
        };

        let mut palette = CommandPaletteState::new(
            static_items,
            initial_files,
            file_target_key,
            file_target_label,
            files_loading,
            files_truncated,
        );
        if let Some(query) = initial_query {
            palette.input.set_query(&query);
            palette.refresh_ranking();
        }
        self.command_palette = Some(palette);
        self.sync_modal_webview_occlusion();
        if closed_kanban || self.ambient_sliver.is_visible() {
            self.reschedule_deadline_timer(cx);
        }
        if should_fetch && let Some(target) = file_target {
            self.spawn_workspace_file_index(target, cx);
        }
    }

    /// Opens the Cmd+K Command Palette, occludes native `WKWebView`s non-destructively, and launches off-thread file indexing with stale-while-revalidate caching.
    pub(crate) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_command_palette_inner(None, cx);
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Clears Command Palette state and restores modal `WKWebView` occlusion, returning `true` if open (`RULE-027`).
    fn close_command_palette_state(&mut self) -> bool {
        if self.command_palette.take().is_some() {
            self.sync_modal_webview_occlusion();
            true
        } else {
            false
        }
    }

    /// Closes the Cmd+K Command Palette, restores modal occlusion, and returns focus to the terminal.
    pub(crate) fn close_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_command_palette_state() {
            self.reschedule_deadline_timer(cx);
            self.focus_handle.focus(window);
            cx.notify();
        }
    }

    /// Dismisses the Cmd+K Command Palette when the GPUI window loses macOS focus without stealing foreground activation.
    fn close_command_palette_on_blur(&mut self) {
        let _ = self.close_command_palette_state();
    }

    /// Toggles one of the clickable prefix filter chips (`@`, `$`, `/`, `#`, `>`) inside the open Command Palette.
    pub(crate) fn toggle_command_palette_prefix(
        &mut self,
        prefix: &str,
        filter: PalettePrefixFilter,
        cx: &mut Context<Self>,
    ) {
        if let Some(palette) = self.command_palette.as_mut() {
            palette.toggle_prefix_filter(prefix, filter);
            cx.notify();
        }
    }

    /// Executes the Command Palette item at `index`, running its secondary action when `secondary` is `true`.
    pub(crate) fn execute_command_palette_index(
        &mut self,
        index: usize,
        secondary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(selected) = self
            .command_palette
            .as_ref()
            .and_then(|palette| palette.ranked_results().get(index))
            .map(|ranked| ranked.item.clone())
        else {
            return;
        };
        self.close_command_palette(window, cx);
        self.execute_command_palette_item(selected, secondary, window, cx);
    }

    /// Resolves the active Session's local or remote workspace target for off-thread file indexing.
    fn resolve_active_file_index_target(&self) -> Option<FileIndexTarget> {
        let controller = self.runtime.controller();
        let active_id = controller.active_session_id()?;
        let session = controller.session(active_id)?;
        let host = controller
            .hosts()
            .iter()
            .find(|candidate| candidate.id == session.host_id)?;
        let decoded_cwd = session
            .working_directory
            .as_deref()
            .and_then(decode_working_directory_path);

        match &host.kind {
            HostKind::Local => {
                let root_dir = decoded_cwd?;
                Some(FileIndexTarget {
                    host_id: host.id.clone(),
                    root_dir,
                    remote_ssh: None,
                })
            }
            HostKind::RemoteSsh { alias } => {
                let host_config = self.remote_host_configs.get(&host.id).cloned();
                let root_dir = decoded_cwd.or_else(|| {
                    host_config
                        .as_ref()
                        .and_then(|cfg| cfg.default_working_directory.clone())
                })?;
                Some(FileIndexTarget {
                    host_id: host.id.clone(),
                    root_dir,
                    remote_ssh: Some(RemoteFileIndexTarget {
                        ssh_alias: alias.clone(),
                        host_config,
                    }),
                })
            }
        }
    }

    /// Runs local or remote workspace file indexing on a `QOS_CLASS_UTILITY` libdispatch queue with generation cancellation.
    fn spawn_workspace_file_index(&mut self, target: FileIndexTarget, cx: &mut Context<Self>) {
        if self.sim_mode {
            return;
        }
        let generation = self.file_index_cache.bump_generation();
        let cache_key = (target.host_id.clone(), target.root_dir.clone());
        self.in_flight_file_index_key = Some(cache_key.clone());
        let target_for_bg = target.clone();
        let task = cx.spawn(async move |this, cx| {
            let outcome = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                index_workspace_target(&target_for_bg)
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                if shell.file_index_cache.generation() != generation {
                    return;
                }
                shell.file_index_task = None;
                shell.in_flight_file_index_key = None;
                match outcome {
                    Ok(index) => {
                        let items = build_file_palette_items(&target, &index);
                        let truncated = index.truncated;
                        let _ = shell.file_index_cache.insert_if_generation_matches(
                            generation,
                            cache_key.clone(),
                            index,
                            Instant::now(),
                        );
                        if let Some(palette) = shell.command_palette.as_mut()
                            && palette.file_target_key() == Some(&cache_key)
                        {
                            palette.apply_file_index_result(Some((items, truncated)), None);
                            cx.notify();
                        }
                    }
                    Err(err) => {
                        if let Some(palette) = shell.command_palette.as_mut()
                            && palette.file_target_key() == Some(&cache_key)
                        {
                            palette.apply_file_index_result(None, Some(err));
                            cx.notify();
                        }
                    }
                }
            });
        });
        self.file_index_task = Some(task);
    }

    /// Builds static Command Palette candidates across Sessions, live terminal text snapshots, synced Tickets, Artifacts/WASM panels, and Quick Actions.
    fn build_command_palette_static_items(&mut self) -> Vec<PaletteItem> {
        let raw_session_lines = self
            .runtime
            .snapshot_all_session_recent_lines(RAW_TERMINAL_SNAPSHOT_LINES_PER_SESSION);
        let controller = self.runtime.controller();
        let terminal_snapshots: Vec<SessionTerminalTextSnapshot> = raw_session_lines
            .into_iter()
            .filter_map(|(session_id, raw_lines)| {
                let session = controller.session(session_id)?;
                Some(SessionTerminalTextSnapshot {
                    session_id,
                    session_title: session.title.clone(),
                    host_label: session.host_id.as_str().to_string(),
                    raw_lines,
                })
            })
            .collect();
        let terminal_text_items = build_terminal_text_palette_items(
            &terminal_snapshots,
            MAX_TERMINAL_SNAPSHOT_LINES_PER_SESSION,
            MAX_TERMINAL_SNAPSHOT_TOTAL_ITEMS,
        );

        let active_session_id = controller.active_session_id();
        let linked_by_ticket = controller.linked_sessions_by_ticket();
        let mut items = Vec::new();

        for (index, session) in controller.sessions().iter().enumerate() {
            let is_active = active_session_id == Some(session.id);
            let cwd = session
                .working_directory
                .as_deref()
                .and_then(decode_working_directory_path);
            let (subtitle, keywords) = format_command_palette_session_meta(
                session.host_id.as_str(),
                session.status,
                cwd.as_deref(),
            );
            items.push(PaletteItem {
                id: format!("session:{}", session.id.raw()),
                category: PaletteCategory::Session,
                title: session.title.clone(),
                subtitle,
                keywords,
                shortcut: None,
                default_priority: u32::try_from(index).unwrap_or(u32::MAX),
                kind: PaletteItemKind::Session {
                    session_id: session.id,
                    status: session.status,
                    is_active,
                },
            });
        }

        items.extend(terminal_text_items);

        let live_sessions_by_pane = self.live_sessions_by_tmux_pane();
        let unattached_panes = self.unattached_live_panes_excluding(&live_sessions_by_pane);
        let unattached_pane_keys: HashSet<(HostId, String)> = unattached_panes
            .iter()
            .map(|pane| (pane.host_id.clone(), pane.tmux_pane_id.clone()))
            .collect();
        for (index, pane) in unattached_panes.iter().enumerate() {
            let mut item = build_attach_pane_palette_item(index, pane);
            if let Some(saved) = self
                .session_history
                .find_by_tmux_pane(&pane.host_id, &pane.tmux_pane_id)
                && saved.title != pane.title
            {
                item.title = format!("Attach: {}", saved.title);
                item.keywords.push(' ');
                item.keywords.push_str(&pane.title);
            }
            items.push(item);
        }

        let now_epoch_ms = current_epoch_ms();
        for (index, entry) in self.session_history.entries().iter().enumerate() {
            if let Some(pane_id) = entry.tmux_pane_id.as_ref()
                && (unattached_pane_keys.contains(&(entry.host_id.clone(), pane_id.clone()))
                    || live_sessions_by_pane
                        .contains_key(&(entry.host_id.clone(), pane_id.clone())))
            {
                continue;
            }
            items.push(build_reopen_session_palette_item(
                index,
                entry,
                now_epoch_ms,
            ));
        }

        for (index, ticket) in self.tickets.records.iter().enumerate() {
            let linked_session_id = linked_by_ticket.get(&ticket.id).copied();
            let link_tag = if linked_session_id.is_some() {
                "linked"
            } else if ticket.open_blocker_count > 0 || !ticket.blocked_by_numbers.is_empty() {
                "blocked"
            } else {
                "ready"
            };
            let labels_joined = ticket.labels.join(" ");
            items.push(PaletteItem {
                id: format!("ticket:{}", ticket.id.as_str()),
                category: PaletteCategory::Ticket,
                title: format!("#{} {}", ticket.number, ticket.title),
                subtitle: format!("{} · {link_tag}", ticket.repository),
                keywords: format!(
                    "ticket issue {} {} {labels_joined}",
                    ticket.number, ticket.repository
                ),
                shortcut: None,
                default_priority: u32::try_from(index).unwrap_or(u32::MAX),
                kind: PaletteItemKind::Ticket {
                    ticket_id: ticket.id.clone(),
                    linked_session_id,
                },
            });
        }

        let mut artifact_priority: u32 = 0;
        if let Some(active_artifact) = self.artifact_panel.active_artifact() {
            let active_label = self
                .artifact_panel
                .custom_title()
                .map(ToString::to_string)
                .unwrap_or_else(|| active_artifact.display_label());
            items.push(PaletteItem {
                id: "artifact:active".into(),
                category: PaletteCategory::Artifact,
                title: format!("Active Artifact: {active_label}"),
                subtitle: format!(
                    "Focus Artifacts tab ({})",
                    active_artifact.kind().badge_label()
                ),
                keywords: "artifact webview preview".into(),
                shortcut: Some("⌘⇧A"),
                default_priority: artifact_priority,
                kind: PaletteItemKind::Artifact(PaletteArtifactAction::FocusActive),
            });
            artifact_priority = artifact_priority.saturating_add(1);
        }

        for panel in self.registered_wasm_panels.values() {
            items.push(PaletteItem {
                id: format!("artifact:wasm:{}", panel.id),
                category: PaletteCategory::Artifact,
                title: format!("WASM Panel: {}", panel.title),
                subtitle: panel.path.clone(),
                keywords: format!("artifact wasm panel {}", panel.id),
                shortcut: None,
                default_priority: artifact_priority,
                kind: PaletteItemKind::Artifact(PaletteArtifactAction::OpenRegisteredWasm {
                    panel_id: panel.id.clone(),
                }),
            });
            artifact_priority = artifact_priority.saturating_add(1);
        }

        if self.artifact_panel.active_artifact().is_some() {
            items.push(PaletteItem {
                id: "artifact:reload".into(),
                category: PaletteCategory::Artifact,
                title: "Reload Active Artifact".into(),
                subtitle: "Reload the headless MCP Artifact host".into(),
                keywords: "artifact reload refresh".into(),
                shortcut: None,
                default_priority: artifact_priority,
                kind: PaletteItemKind::Artifact(PaletteArtifactAction::ReloadActive),
            });
            artifact_priority = artifact_priority.saturating_add(1);
            items.push(PaletteItem {
                id: "artifact:close".into(),
                category: PaletteCategory::Artifact,
                title: "Close Active Artifact".into(),
                subtitle: "Tear down the headless MCP Artifact host and loopback server".into(),
                keywords: "artifact close unload".into(),
                shortcut: None,
                default_priority: artifact_priority,
                kind: PaletteItemKind::Artifact(PaletteArtifactAction::CloseActive),
            });
        }

        let unread_attention = controller.unread_attention_count();
        let attention_subtitle = if unread_attention > 0 {
            format!("{unread_attention} Session(s) waiting for input")
        } else {
            "Focus the next Session needing attention".to_string()
        };

        /// Declarative row specification for a built-in Quick Action item.
        struct QuickActionSpec {
            /// Stable deduplication identifier.
            id: &'static str,
            /// Primary Command Palette row title.
            title: &'static str,
            /// Secondary context description.
            subtitle: String,
            /// Space-separated hidden search keywords.
            keywords: &'static str,
            /// Optional trailing macOS shortcut glyph hint.
            shortcut: Option<&'static str>,
            /// Action payload executed on selection.
            kind: PaletteActionKind,
        }

        let mut action_priority: u32 = 0;
        let quick_actions = [
            QuickActionSpec {
                id: "action:new-session",
                title: "New Session",
                subtitle: "Spawn a new local terminal Session".into(),
                keywords: "new spawn terminal shell tab",
                shortcut: Some("⌘N"),
                kind: PaletteActionKind::NewSession,
            },
            QuickActionSpec {
                id: "action:session-tracker",
                title: "Session Tracker / History",
                subtitle: "Browse and reopen closed Sessions or unattached live panes".into(),
                keywords: "history reopen attach tracker recent closed tmux",
                shortcut: Some("⌘⇧S"),
                kind: PaletteActionKind::OpenSessionTracker,
            },
            QuickActionSpec {
                id: "action:jump-attention",
                title: "Jump to Next Attention Session",
                subtitle: attention_subtitle,
                keywords: "attention waiting unread focus alert",
                shortcut: None,
                kind: PaletteActionKind::JumpNextAttention,
            },
            QuickActionSpec {
                id: "action:toggle-sidebar",
                title: "Toggle Sidebar",
                subtitle: "Switch Left Sessions Sidebar between Expanded and Condensed".into(),
                keywords: "sidebar panel condense expand rail",
                shortcut: Some("⌘\\"),
                kind: PaletteActionKind::ToggleSidebar,
            },
            QuickActionSpec {
                id: "action:cycle-panel-layout",
                title: "Cycle Panels",
                subtitle: "Cycle Left Sidebar and Right Drawer across all 4 layouts".into(),
                keywords: "cycle panels layout sidebar drawer right left sliver",
                shortcut: Some("⌘B"),
                kind: PaletteActionKind::CyclePanelLayout,
            },
            QuickActionSpec {
                id: "action:toggle-right-drawer",
                title: "Toggle Right Drawer",
                subtitle: "Show or hide the Tickets / Artifacts right drawer".into(),
                keywords: "drawer right panel tickets artifacts",
                shortcut: None,
                kind: PaletteActionKind::ToggleRightDrawer,
            },
            QuickActionSpec {
                id: "action:toggle-tickets",
                title: "Toggle Tickets Panel",
                subtitle: "Open or close the Tickets tab in the right drawer".into(),
                keywords: "tickets issues github drawer",
                shortcut: Some("⌘⇧T"),
                kind: PaletteActionKind::ToggleTicketsPanel,
            },
            QuickActionSpec {
                id: "action:open-tickets-kanban",
                title: "Open Tickets Kanban Board",
                subtitle: "Zoom into the 4-column Frontier, Active, Needs Human, and Blocked board"
                    .into(),
                keywords: "tickets kanban board columns frontier active blocked needs human",
                shortcut: Some("⌘M"),
                kind: PaletteActionKind::OpenTicketsKanban,
            },
            QuickActionSpec {
                id: "action:toggle-artifacts",
                title: "Toggle Artifacts Panel",
                subtitle: "Open or close the Artifacts tab in the right drawer".into(),
                keywords: "artifacts webview preview drawer",
                shortcut: Some("⌘⇧A"),
                kind: PaletteActionKind::ToggleArtifactsPanel,
            },
            QuickActionSpec {
                id: "action:toggle-buddies",
                title: "Toggle Buddies",
                subtitle: "Show or hide animated Buddy sprites in the Sidebar".into(),
                keywords: "buddies pets sprites icons",
                shortcut: None,
                kind: PaletteActionKind::ToggleBuddies,
            },
            QuickActionSpec {
                id: "action:toggle-ambient",
                title: "Toggle Ambient Bar",
                subtitle: "Show or hide the top-middle native ambient visualization bar".into(),
                keywords: "ambient sliver bar visualization shader",
                shortcut: Some("⌘⇧V"),
                kind: PaletteActionKind::ToggleAmbientSliver,
            },
            QuickActionSpec {
                id: "action:next-ambient-preset",
                title: "Next Ambient Preset",
                subtitle: format!("Current preset: {}", self.ambient_sliver.preset().label()),
                keywords: "ambient preset cycle visualization",
                shortcut: None,
                kind: PaletteActionKind::NextAmbientPreset,
            },
            QuickActionSpec {
                id: "action:refresh-tickets",
                title: "Refresh All & Redraw Terminal",
                subtitle: "Hard-redraw active terminal, refresh tmux metadata, and sync Tickets"
                    .into(),
                keywords: "refresh reload redraw terminal tmux tickets sync github ghost double text",
                shortcut: Some("⌘R"),
                kind: PaletteActionKind::RefreshTickets,
            },
            QuickActionSpec {
                id: "action:zoom-in-terminal",
                title: "Zoom In Terminal",
                subtitle: format!(
                    "Increase terminal font size (current: {} px)",
                    clamp_terminal_font_size_px(self.app_settings.terminal_font_size_px)
                ),
                keywords: "zoom in font size larger bigger terminal text",
                shortcut: Some("⌘+"),
                kind: PaletteActionKind::ZoomInTerminal,
            },
            QuickActionSpec {
                id: "action:zoom-out-terminal",
                title: "Zoom Out Terminal",
                subtitle: format!(
                    "Decrease terminal font size (current: {} px)",
                    clamp_terminal_font_size_px(self.app_settings.terminal_font_size_px)
                ),
                keywords: "zoom out font size smaller terminal text",
                shortcut: Some("⌘−"),
                kind: PaletteActionKind::ZoomOutTerminal,
            },
            QuickActionSpec {
                id: "action:reset-terminal-zoom",
                title: "Reset Terminal Zoom",
                subtitle: format!("Reset terminal font size to {DEFAULT_TERMINAL_FONT_SIZE_PX} px"),
                keywords: "zoom reset font size default 13 terminal text",
                shortcut: Some("⌘0"),
                kind: PaletteActionKind::ResetTerminalZoom,
            },
            QuickActionSpec {
                id: "action:reset-layout",
                title: "Reset Panel Layout",
                subtitle: "Restore default Sidebar, Right Drawer, and width overrides".into(),
                keywords: "layout reset default panels",
                shortcut: Some("⌘⇧0"),
                kind: PaletteActionKind::ResetLayout,
            },
        ];

        for spec in quick_actions {
            items.push(PaletteItem {
                id: spec.id.into(),
                category: PaletteCategory::Action,
                title: spec.title.into(),
                subtitle: spec.subtitle,
                keywords: spec.keywords.into(),
                shortcut: spec.shortcut,
                default_priority: action_priority,
                kind: PaletteItemKind::Action(spec.kind),
            });
            action_priority = action_priority.saturating_add(1);
        }

        for preset in ThemePreset::ALL {
            let is_current = self.theme_preset == preset;
            items.push(PaletteItem {
                id: format!("action:theme:{}", preset.as_str()),
                category: PaletteCategory::Action,
                title: format!("Theme: {}", preset.label()),
                subtitle: if is_current {
                    "Active theme preset".into()
                } else {
                    "Switch cockpit color palette".into()
                },
                keywords: format!(
                    "theme color appearance {} {}",
                    preset.as_str(),
                    preset.label()
                ),
                shortcut: if is_current { Some("active") } else { None },
                default_priority: action_priority,
                kind: PaletteItemKind::Action(PaletteActionKind::SetTheme(preset)),
            });
            action_priority = action_priority.saturating_add(1);
        }

        items
    }

    /// Routes keyboard events while the Command Palette is open, guaranteeing zero keystroke leakage to the terminal PTY.
    fn handle_command_palette_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let mods = to_key_modifiers(keystroke.modifiers);

        let Some(palette) = self.command_palette.as_mut() else {
            return;
        };
        let result_count = palette.ranked_results().len();
        let action = palette.input.handle_key(
            keystroke.key.as_str(),
            keystroke.key_char.as_deref(),
            mods,
            result_count,
        );

        match action {
            PaletteKeyAction::PassThroughQuit => {}
            PaletteKeyAction::Dismiss => {
                cx.stop_propagation();
                self.close_command_palette(window, cx);
            }
            PaletteKeyAction::SelectPrev | PaletteKeyAction::SelectNext => {
                palette.scroll_selected_into_view();
                cx.stop_propagation();
                cx.notify();
            }
            PaletteKeyAction::QueryChanged => {
                palette.refresh_ranking();
                palette.scroll_selected_into_view();
                cx.stop_propagation();
                cx.notify();
            }
            PaletteKeyAction::SelectionHighlightChanged => {
                cx.stop_propagation();
                cx.notify();
            }
            PaletteKeyAction::PasteClipboard => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                    && palette.input.paste(&text)
                {
                    palette.refresh_ranking();
                    palette.scroll_selected_into_view();
                    cx.notify();
                }
                cx.stop_propagation();
            }
            PaletteKeyAction::CopySelected => {
                cx.stop_propagation();
                let copy_query = palette.input.is_all_selected();
                let query_copy = palette.input.query().to_string();
                let selected_item = palette.selected_item().map(|entry| entry.item.clone());
                if copy_query && !query_copy.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(query_copy));
                } else if let Some(item) = selected_item
                    && let Some(text) = self.resolve_palette_copy_text(&item)
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    if matches!(item.kind, PaletteItemKind::File { .. }) {
                        self.close_command_palette(window, cx);
                    }
                }
            }
            PaletteKeyAction::ExecutePrimary => {
                cx.stop_propagation();
                let index = palette.input.selected_index();
                self.execute_command_palette_index(index, false, window, cx);
            }
            PaletteKeyAction::ExecuteSecondary => {
                cx.stop_propagation();
                let index = palette.input.selected_index();
                self.execute_command_palette_index(index, true, window, cx);
            }
            PaletteKeyAction::Consumed => {
                cx.stop_propagation();
            }
        }
    }

    /// Resolves clipboard copy text for `Cmd+C` on a Command Palette item (full path for Files, URL for Tickets, title otherwise).
    fn resolve_palette_copy_text(&self, item: &PaletteItem) -> Option<String> {
        match &item.kind {
            PaletteItemKind::File {
                root_dir,
                relative_path,
                ..
            } => Some(join_workspace_path(root_dir, relative_path)),
            PaletteItemKind::Ticket { ticket_id, .. } => self
                .tickets
                .records
                .iter()
                .find(|record| &record.id == ticket_id)
                .map(|record| record.url.clone())
                .or_else(|| Some(item.title.clone())),
            PaletteItemKind::ReopenSession(entry) => Some(copy_text_for_history_target(
                entry.working_directory.as_deref(),
                &entry.title,
            )),
            PaletteItemKind::AttachUnattachedPane(pane) => Some(copy_text_for_history_target(
                pane.working_directory.as_deref(),
                &pane.title,
            )),
            _ => Some(item.title.clone()),
        }
    }

    /// Dispatches the selected `PaletteItem` after the Command Palette modal has closed and restored `WKWebView`s.
    fn execute_command_palette_item(
        &mut self,
        item: PaletteItem,
        secondary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match item.kind {
            PaletteItemKind::Session { session_id, .. }
            | PaletteItemKind::TerminalText { session_id } => {
                self.focus_session_by_id(session_id, window, cx);
            }
            PaletteItemKind::AttachUnattachedPane(pane) => {
                self.attach_unattached_pane(pane, None, window, cx);
            }
            PaletteItemKind::ReopenSession(entry) => {
                self.reopen_session_from_history(entry, window, cx);
            }
            PaletteItemKind::File {
                root_dir,
                relative_path,
                is_remote,
                ..
            } => {
                if secondary {
                    let full_path = join_workspace_path(&root_dir, &relative_path);
                    if is_remote {
                        match format_shell_path(&full_path) {
                            Ok(formatted) => self.paste_text_to_active(&formatted, cx),
                            Err(err) => {
                                self.last_error = Some(err.to_string());
                                cx.notify();
                            }
                        }
                    } else {
                        self.open_local_path_in_system(&full_path, cx);
                    }
                } else {
                    match format_shell_path(&relative_path) {
                        Ok(formatted) => self.paste_text_to_active(&formatted, cx),
                        Err(err) => {
                            self.last_error = Some(err.to_string());
                            cx.notify();
                        }
                    }
                }
            }
            PaletteItemKind::Ticket { ticket_id, .. } => {
                if self
                    .runtime
                    .controller()
                    .linked_sessions_by_ticket()
                    .contains_key(&ticket_id)
                {
                    self.focus_ticket_by_id(&ticket_id, window, cx);
                } else if let Some(record) = self
                    .tickets
                    .records
                    .iter()
                    .find(|candidate| candidate.id == ticket_id)
                    .cloned()
                {
                    self.select_right_drawer_tab(RightDrawerTab::Tickets, window, cx);
                    self.open_dispatch_launcher(record, window, cx);
                }
            }
            PaletteItemKind::Artifact(action) => match action {
                PaletteArtifactAction::FocusActive
                | PaletteArtifactAction::OpenSampleWasm
                | PaletteArtifactAction::OpenSampleHtml
                | PaletteArtifactAction::OpenFilePicker
                | PaletteArtifactAction::OpenClipboard => {
                    self.select_right_drawer_tab(RightDrawerTab::Artifact, window, cx);
                }
                PaletteArtifactAction::OpenRegisteredWasm { panel_id, .. } => {
                    self.open_registered_wasm_panel(&panel_id, cx);
                }
                PaletteArtifactAction::ReloadActive => self.reload_artifact_panel(cx),
                PaletteArtifactAction::CloseActive => self.close_artifact_panel(window, cx),
            },
            PaletteItemKind::Action(action) => match action {
                PaletteActionKind::NewSession => self.spawn_new_session(window, cx),
                PaletteActionKind::OpenSessionTracker => self.open_session_tracker(window, cx),
                PaletteActionKind::ToggleSidebar => self.toggle_sidebar_condensed(window, cx),
                PaletteActionKind::CyclePanelLayout => self.cycle_panel_layout_panels(window, cx),
                PaletteActionKind::ToggleRightDrawer => self.toggle_right_drawer(window, cx),
                PaletteActionKind::ToggleTicketsPanel => self.toggle_tickets_panel(window, cx),
                PaletteActionKind::OpenTicketsKanban => self.open_tickets_kanban(window, cx),
                PaletteActionKind::ToggleArtifactsPanel => self.toggle_artifact_panel(window, cx),
                PaletteActionKind::ToggleBuddies => self.toggle_buddies_panel(window, cx),
                PaletteActionKind::ToggleAmbientSliver => self.toggle_ambient_sliver(window, cx),
                PaletteActionKind::NextAmbientPreset => self.next_ambient_preset(window, cx),
                PaletteActionKind::SetTheme(preset) => self.set_theme_preset(preset, cx),
                PaletteActionKind::RefreshTickets => self.refresh_all_and_redraw_terminal(cx),
                PaletteActionKind::ZoomInTerminal => self.zoom_in_terminal_font(Some(window), cx),
                PaletteActionKind::ZoomOutTerminal => self.zoom_out_terminal_font(Some(window), cx),
                PaletteActionKind::ResetTerminalZoom => {
                    self.reset_terminal_font_size(Some(window), cx);
                }
                PaletteActionKind::JumpNextAttention => {
                    self.jump_next_attention_session(window, cx);
                }
                PaletteActionKind::ResetLayout => self.reset_panel_layout(window, cx),
            },
        }
    }

    /// Builds a lookup of currently open live Sessions keyed by `(host_id, tmux_pane_id)` (`RULE-027`).
    fn live_sessions_by_tmux_pane(&self) -> HashMap<(HostId, String), SessionId> {
        let backend = self.runtime.session_backend();
        let mut live = HashMap::new();
        for session in self.runtime.controller().sessions() {
            if let Some(pane_id) = backend.session_tmux_pane_id(session.id) {
                live.entry((session.host_id.clone(), pane_id))
                    .or_insert(session.id);
            }
        }
        live
    }

    /// Projects any live unattached `tmux` panes into the pure `&[UnattachedPaneItem]` seam consumed
    /// by both the Session Tracker modal and `Cmd+K` Command Palette (`RULE-027`), excluding panes
    /// already present in `live_sessions`.
    fn unattached_live_panes_excluding(
        &self,
        live_sessions: &HashMap<(HostId, String), SessionId>,
    ) -> Vec<UnattachedPaneItem> {
        self.unadopted_remote_panes
            .iter()
            .filter(|discovered| {
                !live_sessions
                    .contains_key(&(discovered.host_id.clone(), discovered.pane.pane_id.clone()))
            })
            .map(|discovered| UnattachedPaneItem {
                host_id: discovered.host_id.clone(),
                tmux_pane_id: discovered.pane.pane_id.clone(),
                tmux_window_id: discovered.pane.window_id.clone(),
                title: discovered.display_title(),
                working_directory: discovered.pane.working_directory.clone(),
                current_command: discovered.pane.current_command.clone(),
            })
            .collect()
    }

    /// Toggles the `Cmd+Shift+S` Session Tracker & History modal open or closed.
    pub(crate) fn toggle_session_tracker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_confirm_modal.is_some() {
            return;
        }
        if self.session_tracker.is_some() {
            self.close_session_tracker(window, cx);
        } else {
            self.open_session_tracker(window, cx);
        }
    }

    /// Returns the Unix epoch millisecond clock used by Session Tracker relative closed-age labels (`RULE-027`).
    fn session_tracker_epoch_ms(&self) -> u64 {
        #[cfg(any(test, feature = "sim-harness"))]
        if self.sim_mode {
            return self.sim_epoch_ms;
        }
        current_epoch_ms()
    }

    /// Opens the searchable `Cmd+Shift+S` Session Tracker & History modal without requiring a `Window`, occluding native `WKWebView`s (`RULE-027`).
    pub(crate) fn open_session_tracker_headless(&mut self, cx: &mut Context<Self>) {
        self.command_palette = None;
        let _ = self.prepare_for_full_window_modal();

        let live_sessions = self.live_sessions_by_tmux_pane();
        let unattached = self.unattached_live_panes_excluding(&live_sessions);
        let now_epoch_ms = self.session_tracker_epoch_ms();
        let tracker = SessionTrackerState::new_with_live_sessions(
            &unattached,
            self.session_history.entries(),
            live_sessions,
            now_epoch_ms,
        );
        self.session_tracker = Some(tracker);
        self.sync_modal_webview_occlusion();
        self.reschedule_deadline_timer(cx);
        cx.notify();
    }

    /// Opens the searchable `Cmd+Shift+S` Session Tracker & History modal, occluding native `WKWebView`s.
    pub(crate) fn open_session_tracker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_session_tracker_headless(cx);
        self.focus_handle.focus(window);
    }

    /// Closes the Session Tracker modal state and restores `WKWebView`/ambient occlusion, returning `true` if it was open.
    fn close_session_tracker_state(&mut self) -> bool {
        if self.session_tracker.take().is_some() {
            self.sync_modal_webview_occlusion();
            true
        } else {
            false
        }
    }

    /// Closes the Session Tracker modal, restores terminal focus, and notifies GPUI.
    pub(crate) fn close_session_tracker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_session_tracker_state() {
            self.reschedule_deadline_timer(cx);
            self.focus_handle.focus(window);
            cx.notify();
        }
    }

    /// Silently dismisses the Session Tracker when the main window loses focus so macOS blur leaves clean occlusion state.
    fn close_session_tracker_on_blur(&mut self) {
        let _ = self.close_session_tracker_state();
    }

    /// Routes keyboard events while the Session Tracker modal is open, preventing keystroke leakage to the PTY.
    fn handle_session_tracker_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let mods = to_key_modifiers(keystroke.modifiers);

        let Some(tracker) = self.session_tracker.as_mut() else {
            return;
        };
        let result_count = tracker.ranked_items().len();
        let action = tracker.input.handle_key_with_dismiss_chord(
            keystroke.key.as_str(),
            keystroke.key_char.as_deref(),
            mods,
            result_count,
            "s",
            true,
        );

        match action {
            PaletteKeyAction::PassThroughQuit => {}
            PaletteKeyAction::Dismiss => {
                cx.stop_propagation();
                self.close_session_tracker(window, cx);
            }
            PaletteKeyAction::SelectPrev | PaletteKeyAction::SelectNext => {
                tracker.scroll_selected_into_view();
                cx.stop_propagation();
                cx.notify();
            }
            PaletteKeyAction::QueryChanged => {
                tracker.refresh_ranking();
                tracker.scroll_selected_into_view();
                cx.stop_propagation();
                cx.notify();
            }
            PaletteKeyAction::SelectionHighlightChanged => {
                cx.stop_propagation();
                cx.notify();
            }
            PaletteKeyAction::PasteClipboard => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                    && tracker.input.paste(&text)
                {
                    tracker.refresh_ranking();
                    tracker.scroll_selected_into_view();
                    cx.notify();
                }
                cx.stop_propagation();
            }
            PaletteKeyAction::CopySelected => {
                cx.stop_propagation();
                let copy_query = tracker.input.is_all_selected();
                let query_copy = tracker.input.query().to_string();
                let selected_copy = tracker.selected_item().map(|entry| {
                    copy_text_for_history_target(entry.item.working_directory(), entry.item.title())
                });
                if copy_query && !query_copy.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(query_copy));
                } else if let Some(text) = selected_copy {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            PaletteKeyAction::ExecutePrimary | PaletteKeyAction::ExecuteSecondary => {
                cx.stop_propagation();
                let index = tracker.input.selected_index();
                self.execute_session_tracker_index(index, window, cx);
            }
            PaletteKeyAction::Consumed => {
                cx.stop_propagation();
            }
        }
    }

    /// Executes the ranked Session Tracker row at `index` after dismissing the modal cleanly.
    pub(crate) fn execute_session_tracker_index(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(selected) = self
            .session_tracker
            .as_ref()
            .and_then(|tracker| tracker.ranked_items().get(index))
            .map(|entry| entry.item.clone())
        else {
            return;
        };
        self.close_session_tracker(window, cx);
        self.execute_session_tracker_item(selected, window, cx);
    }

    /// Dispatches live-session focus, live pane re-attachment, or closed-session reopening for a Session Tracker row.
    fn execute_session_tracker_item(
        &mut self,
        item: SessionTrackerItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let live_sessions = self.live_sessions_by_tmux_pane();
        let unattached = self.unattached_live_panes_excluding(&live_sessions);
        match resolve_session_tracker_action(&item, &live_sessions, &unattached) {
            SessionTrackerAction::FocusLiveSession(existing_id) => {
                self.focus_session_by_id(existing_id, window, cx);
            }
            SessionTrackerAction::AttachUnattachedPane {
                pane,
                restored_metadata,
            } => {
                self.attach_unattached_pane(pane, restored_metadata.as_ref(), window, cx);
            }
            SessionTrackerAction::ReopenClosedSession(entry) => {
                self.reopen_session_from_history(entry, window, cx);
            }
        }
    }

    /// Removes one closed Session entry from `session-history.json` and refreshes any open Session Tracker modal.
    pub(crate) fn delete_session_history_entry(
        &mut self,
        entry: SessionHistoryEntry,
        cx: &mut Context<Self>,
    ) {
        if self.session_history.remove_entry(&entry) {
            self.persist_session_history_now();
            self.refresh_open_session_tracker();
            cx.notify();
        }
    }

    /// Clears all closed Session history entries from `session-history.json` and refreshes any open Session Tracker modal.
    pub(crate) fn clear_session_history(&mut self, cx: &mut Context<Self>) {
        if self.session_history.clear() {
            self.persist_session_history_now();
            self.refresh_open_session_tracker();
            cx.notify();
        }
    }

    /// Refreshes the open Session Tracker modal's backing slices without discarding the typed search query.
    fn refresh_open_session_tracker(&mut self) {
        if self.session_tracker.is_none() {
            return;
        }
        let live_sessions = self.live_sessions_by_tmux_pane();
        let unattached = self.unattached_live_panes_excluding(&live_sessions);
        let now_epoch_ms = self.session_tracker_epoch_ms();
        if let Some(tracker) = self.session_tracker.as_mut() {
            tracker.replace_data_with_live_sessions(
                &unattached,
                self.session_history.entries(),
                live_sessions,
                now_epoch_ms,
            );
        }
    }

    /// Returns an already-open live Session bound to `(host_id, tmux_pane_id)`, if any, so attach/reopen never spawns duplicates.
    fn find_live_session_for_tmux_pane(
        &self,
        host_id: &HostId,
        tmux_pane_id: &str,
    ) -> Option<SessionId> {
        let backend = self.runtime.session_backend();
        self.runtime
            .controller()
            .sessions()
            .iter()
            .find(|session| {
                &session.host_id == host_id
                    && backend.session_tmux_pane_id(session.id).as_deref() == Some(tmux_pane_id)
            })
            .map(|session| session.id)
    }

    /// Restores Buddy and unlinked Ticket metadata from a closed history entry onto `session_id` without
    /// stealing a Ticket link currently owned by another live Session (`RULE-027`).
    fn restore_history_entry_metadata(
        &mut self,
        session_id: SessionId,
        entry: &SessionHistoryEntry,
    ) {
        let mut persisted = entry.to_persisted_session();
        if let Some(ticket_id) = persisted.linked_ticket_id.as_ref()
            && self
                .runtime
                .controller()
                .linked_sessions_by_ticket()
                .contains_key(ticket_id)
        {
            persisted.linked_ticket_id = None;
        }
        let linked_ticket = persisted.linked_ticket_id.is_some();
        if let Err(err) = apply_restored_session_metadata(
            &mut self.runtime,
            &mut self.buddies.controller,
            session_id,
            &persisted,
        ) {
            eprintln!("owo-mux failed to restore history metadata for session {session_id}: {err}");
        }
        if linked_ticket {
            self.sync_tickets_to_controller();
        }
    }

    /// Re-attaches a live unattached `tmux` pane into the Sidebar without spawning a duplicate,
    /// restoring title, Buddy, and linked Ticket metadata from any matching history entry.
    fn attach_unattached_pane(
        &mut self,
        pane: UnattachedPaneItem,
        restored_metadata: Option<&SessionHistoryEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(existing_id) =
            self.find_live_session_for_tmux_pane(&pane.host_id, &pane.tmux_pane_id)
        {
            self.focus_session_by_id(existing_id, window, cx);
            return;
        }

        let effective_metadata = restored_metadata.cloned().or_else(|| {
            self.session_history
                .find_by_tmux_pane(&pane.host_id, &pane.tmux_pane_id)
                .cloned()
        });
        let title = effective_metadata
            .as_ref()
            .map(|entry| entry.title.clone())
            .unwrap_or_else(|| pane.title.clone());
        let discovered = DiscoveredRemotePane {
            host_id: pane.host_id.clone(),
            pane: TmuxPaneInfo {
                session_id: String::new(),
                session_name: String::new(),
                window_id: pane.tmux_window_id.clone(),
                window_name: pane.title.clone(),
                pane_id: pane.tmux_pane_id.clone(),
                working_directory: pane.working_directory.clone(),
                is_dead: false,
                dead_status: None,
                dead_signal: None,
                pane_pid: None,
                current_command: pane.current_command.clone(),
                pane_title: None,
            },
        };

        let adopted = self.runtime.adopt_session(
            &discovered.host_id,
            title,
            discovered.pane.working_directory.clone(),
        );
        match adopted {
            Ok(session_id) => {
                let viewport = self.runtime.viewport_size();
                if let Err(err) =
                    self.runtime
                        .session_backend_mut()
                        .adopt_pane(session_id, &discovered, viewport)
                {
                    if let Err(close_err) = self.runtime.close_session(session_id) {
                        eprintln!(
                            "owo-mux failed to roll back unattached pane {session_id}: {close_err}"
                        );
                    }
                    self.finish_session_spawn(Err(err), window, cx);
                    return;
                }
                self.unadopted_remote_panes.retain(|entry| {
                    !(entry.host_id == pane.host_id && entry.pane.pane_id == pane.tmux_pane_id)
                });
                clear_dismissed_remote_pane(
                    &mut self.dismissed_remote_panes,
                    &pane.host_id,
                    &pane.tmux_pane_id,
                );
                self.startup_fallback_shell_pending = false;
                if let Some(entry) = effective_metadata.as_ref() {
                    self.restore_history_entry_metadata(session_id, entry);
                }
                if let Err(err) = self.runtime.focus_session(session_id) {
                    eprintln!("owo-mux failed to focus newly attached session {session_id}: {err}");
                }
                self.finish_session_spawn(Ok(session_id), window, cx);
            }
            Err(err) => self.finish_session_spawn(Err(err), window, cx),
        }
    }

    /// Reopens a closed Session from `session-history.json`, focusing an already-open live Session or
    /// re-attaching a matching live unattached `tmux` pane before spawning a fresh Session.
    fn reopen_session_from_history(
        &mut self,
        entry: SessionHistoryEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let live_sessions = self.live_sessions_by_tmux_pane();
        let unattached = self.unattached_live_panes_excluding(&live_sessions);
        let entry = match resolve_session_tracker_action(
            &SessionTrackerItem::PreviousSession(entry),
            &live_sessions,
            &unattached,
        ) {
            SessionTrackerAction::FocusLiveSession(existing_id) => {
                self.focus_session_by_id(existing_id, window, cx);
                return;
            }
            SessionTrackerAction::AttachUnattachedPane {
                pane,
                restored_metadata,
            } => {
                self.attach_unattached_pane(pane, restored_metadata.as_ref(), window, cx);
                return;
            }
            SessionTrackerAction::ReopenClosedSession(entry) => entry,
        };

        let host_registered = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .any(|host| host.id == entry.host_id);
        if !host_registered {
            self.last_error = Some(format!(
                "Cannot reopen `{}`: Host `{}` is not configured",
                entry.title, entry.host_id
            ));
            cx.notify();
            return;
        }

        let working_directory = if entry.host_id == *self.runtime.local_host_id() {
            let home_dir = std::env::var("HOME")
                .ok()
                .filter(|home| !home.trim().is_empty());
            resolve_restored_working_directory(
                entry.working_directory.as_deref(),
                home_dir.as_deref(),
                Path::is_dir,
            )
        } else {
            entry.working_directory.clone()
        };

        let result = self.runtime.spawn_session(
            &entry.host_id,
            entry.title.clone(),
            None,
            Vec::new(),
            working_directory,
        );
        if let Ok(session_id) = result {
            self.restore_history_entry_metadata(session_id, &entry);
        }
        self.finish_session_spawn(result, window, cx);
    }

    /// Pastes `text` into the active Session PTY via bracketed paste, updating snapshot dirtiness and surfacing errors cleanly.
    fn paste_text_to_active(&mut self, text: &str, cx: &mut Context<Self>) {
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        match self.runtime.send_paste_to_active(text) {
            Ok(_) => {
                self.last_error = None;
                self.snapshot_dirty = true;
                self.terminal_selection.clear();
                self.reschedule_deadline_timer_if_sooner(cx);
                cx.notify();
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    /// Launches macOS `open -- <path>` on a `QOS_CLASS_UTILITY` queue so the child process is always reaped cleanly and failures surface in `last_error`.
    fn open_local_path_in_system(&mut self, full_path: &str, cx: &mut Context<Self>) {
        self.open_local_path_in_system_with_banner(full_path, false, cx);
    }

    /// Launches macOS `open -- <path>` on a `QOS_CLASS_UTILITY` queue, routing any failure to `last_error` and optionally the Artifacts error banner (`RULE-027`).
    fn open_local_path_in_system_with_banner(
        &mut self,
        full_path: &str,
        surface_in_artifacts: bool,
        cx: &mut Context<Self>,
    ) {
        let target_path = full_path.to_string();
        cx.spawn(async move |this, cx| {
            let path_for_bg = target_path.clone();
            let outcome = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                Command::new("open")
                    .arg("--")
                    .arg(&path_for_bg)
                    .stdin(Stdio::null())
                    .output()
            })
            .await;

            let error_msg = match outcome {
                Ok(output) if output.status.success() => None,
                Ok(output) => {
                    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                    if stderr.is_empty() {
                        Some(format!(
                            "failed to open `{target_path}` (exit status {})",
                            output.status
                        ))
                    } else {
                        Some(format!("failed to open `{target_path}`: {stderr}"))
                    }
                }
                Err(err) => Some(format!("failed to open `{target_path}`: {err}")),
            };
            if let Some(message) = error_msg {
                let _ = this.update(cx, |shell, cx| {
                    if surface_in_artifacts {
                        shell.artifact_panel.set_error(message.clone());
                    }
                    shell.last_error = Some(message);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Opens a previously registered custom Rust -> WASM Panel inside the headless MCP Artifact host (`PROG-064`).
    fn open_registered_wasm_panel(&mut self, panel_id: &str, cx: &mut Context<Self>) {
        let Some(registered) = self.registered_wasm_panels.get(panel_id).cloned() else {
            return;
        };
        let resolved = match ArtifactResolver::resolve_target(&ArtifactTarget::WasmModuleDirectory(
            registered.path.clone(),
        )) {
            Ok(resolved) => resolved,
            Err(err) => {
                self.artifact_panel.set_error(err.to_string());
                cx.notify();
                return;
            }
        };
        if !self.ensure_artifact_panel_open(cx) {
            cx.notify();
            return;
        }
        self.remote_artifact_fetch.invalidate();
        match self.artifact_panel.open_artifact(resolved) {
            Ok(()) => {
                self.artifact_panel.set_custom_title(Some(registered.title));
                self.artifact_panel.invalidate_bounds();
                self.active_wasm_panel_id = Some(panel_id.to_string());
                self.sync_artifact_hot_reload_task(cx);
            }
            Err(err) => {
                self.artifact_panel.set_error(err.to_string());
                self.sync_artifact_hot_reload_task(cx);
            }
        }
        cx.notify();
    }

    /// Renders the Left Sidebar subtree inside `SidebarPanelView` for `AnyView::cached` isolation.
    fn render_sidebar_panel_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let now_ms = if self.sim_mode {
            SIM_BREATHING_NOW_MS
        } else {
            self.elapsed_ms()
        };
        let colors = self.theme_colors;
        let controller = self.runtime.controller();
        let right_drawer_hidden = controller.active_right_drawer_tab().is_none();
        let sidebar_mode = self.sidebar_mode;
        let active_sidebar_rename = if sidebar_mode == SidebarMode::Expanded {
            self.sidebar_rename
                .as_ref()
                .filter(|rename| match rename.target() {
                    SidebarRenameTarget::Session(session_id) => {
                        controller.session(*session_id).is_some()
                    }
                    SidebarRenameTarget::Folder(folder_id) => {
                        controller.folder(folder_id).is_some()
                    }
                })
        } else {
            None
        };
        let active_buddy_picker_session_id = self
            .buddy_picker
            .as_ref()
            .filter(|picker| controller.session(picker.session_id).is_some())
            .map(|picker| picker.session_id);
        let active_sidebar_drag = self
            .sidebar_drag
            .as_ref()
            .filter(|drag| is_sidebar_drag_valid(controller, drag));
        render_sidebar_panel(
            controller,
            &mut self.buddies,
            sidebar_mode,
            active_sidebar_rename,
            active_buddy_picker_session_id,
            active_sidebar_drag,
            &self.sidebar_item_spans,
            right_drawer_hidden,
            now_ms,
            colors,
            window,
            cx,
        )
    }

    /// Renders the top Ambient visualization bar inside `AmbientPanelView` for `AnyView::cached` isolation.
    fn render_ambient_panel_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let now_ms = self.elapsed_ms();
        self.ambient_sliver.prepare_frame_for_render(now_ms);
        for retired in self.ambient_sliver.drain_droppable_frames() {
            cx.drop_image(retired, Some(window));
        }
        render_ambient_sliver(&self.ambient_sliver, self.theme_colors, cx).into_any_element()
    }

    /// Builds lightweight deterministic WASM plugin summaries for the Context Drawer tile grid.
    fn context_drawer_wasm_plugin_summaries(&self) -> Vec<ContextDrawerWasmPluginSummary> {
        self.registered_wasm_panels
            .values()
            .map(|panel| {
                let revision = if self.active_wasm_panel_id.as_deref() == Some(panel.id.as_str()) {
                    self.artifact_panel.revision().unwrap_or(1)
                } else {
                    1
                };
                ContextDrawerWasmPluginSummary {
                    id: panel.id.clone(),
                    title: panel.title.clone(),
                    revision,
                }
            })
            .collect()
    }

    /// Renders the collapsible Context Drawer (or a zero-width empty element when hidden) inside `RightDrawerPanelView` for `AnyView::cached` isolation.
    fn render_right_drawer_panel_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        for retired in self.artifact_snapshot_cache.drain_droppable_images() {
            cx.drop_image(retired, Some(window));
        }
        let viewport_width_px = f32::from(window.viewport_size().width);
        let sidebar_width_px = self.current_sidebar_width_px();
        let active_right_tab = self.runtime.controller().active_right_drawer_tab();
        let right_layout = resolve_right_drawer_layout_widths(
            &self.right_drawer_resize,
            active_right_tab,
            viewport_width_px,
            sidebar_width_px,
        );
        let Some((active_tab, drawer_width_px)) =
            active_right_tab.zip(right_layout.open_drawer_width_px)
        else {
            self.dismiss_artifact_hover_preview_internal();
            return div().w_0().h_0().into_any_element();
        };
        let wasm_plugins = self.context_drawer_wasm_plugin_summaries();
        let dictation_visible = self.effective_speak_transcripts_enabled();
        let control_visible = self.effective_control_tile_visible();
        let active_plugin = resolve_active_context_plugin(
            active_tab,
            self.active_context_override.as_ref(),
            dictation_visible,
            control_visible,
            &wasm_plugins,
        );
        let viewport_height_px = f32::from(window.viewport_size().height);
        let status_bar_height_px = if self.app_settings.status_bar.visible {
            STATUS_BAR_HEIGHT_PX
        } else {
            0.0
        };
        let drawer_body_width_px =
            (drawer_width_px - crate::theme::RIGHT_DRAWER_DIVIDER_WIDTH_PX).max(0.0);
        let drawer_body_height_px =
            (viewport_height_px - crate::theme::PANEL_HEADER_HEIGHT_PX - status_bar_height_px)
                .max(0.0);
        let preview_layout =
            compute_artifact_preview_layout(drawer_body_width_px, drawer_body_height_px);
        let active_session_id = self.runtime.controller().active_session_id();
        let preview_matches_session = self
            .artifact_hover_preview
            .active_preview()
            .is_none_or(|active| active_session_id == Some(active.key.session_id));
        if active_plugin != ContextPluginId::Artifacts
            || !self.can_show_artifact_hover_preview()
            || !preview_matches_session
        {
            self.dismiss_artifact_hover_preview_internal();
        }
        let preview = (active_plugin == ContextPluginId::Artifacts
            && self.can_show_artifact_hover_preview())
        .then(|| self.artifact_hover_preview.active_preview())
        .flatten()
        .map(|active| ArtifactPreviewProps {
            title: active.title.as_str(),
            status: &active.status,
            layout: preview_layout,
        });
        let now_ms = self.elapsed_ms();
        let tickets_subtitle = self.tickets.current_repo.as_ref().map(RepoSlug::name);
        let controller = self.runtime.controller();
        render_right_drawer(
            controller,
            RightDrawerProps {
                active_plugin,
                dictation_visible,
                control_visible,
                addons: &self.addons_state,
                width_px: drawer_width_px,
                is_resizing: self.right_drawer_resize.is_dragging(),
                tickets: &self.tickets,
                tickets_subtitle,
                now_ms,
                artifact_list: ArtifactListProps {
                    items: self.runtime.active_session_artifacts(),
                    local_host_id: self.runtime.local_host_id(),
                    loading_status: self.remote_artifact_fetch.in_flight_label(),
                    error_message: self.artifact_panel.error_message(),
                    show_configure_hosts: self.artifact_panel.show_configure_hosts(),
                    preview,
                },
                transcripts: &self.transcripts_panel,
                wasm_plugins: &wasm_plugins,
            },
            self.theme_colors,
            cx,
        )
        .into_any_element()
    }

    /// Projects the Bottom Status Bar view model when visible and non-empty (`RULE-027`).
    fn build_status_bar_view(&self) -> Option<owo_mux_core::StatusBarView> {
        if !self.app_settings.status_bar.visible {
            return None;
        }
        let controller = self.runtime.controller();
        let active_session = controller
            .active_session_id()
            .and_then(|id| controller.session(id));
        let active_host_id = self.active_status_bar_host_id();
        let active_host_label = controller
            .hosts()
            .iter()
            .find(|host| host.id == active_host_id)
            .map(|host| host.label.as_str());
        let telemetry = active_session
            .map(|session| session.telemetry.clone())
            .unwrap_or_default();
        let (usage_state, usage_now_epoch_secs) =
            match self.status_bar_usage_by_host.get(&active_host_id) {
                Some(cached) => (&cached.state, cached.estimated_now_epoch_secs()),
                None => (&UsageCacheState::Missing, current_epoch_secs()),
            };
        let mut effective_status_bar = self.app_settings.status_bar;
        if !self.bridges_config.usage_pill_enabled {
            effective_status_bar.show_5h_quota = false;
            effective_status_bar.show_7d_quota = false;
            effective_status_bar.show_pace = false;
        }
        let agy_context = active_session.and_then(|session| {
            if session.detected_agent == DetectedAgentKind::GeminiAntigravity
                && !self.runtime.has_primary_context_telemetry(session.id)
            {
                self.status_bar_agy_context_by_session.get(&session.id)
            } else {
                None
            }
        });
        let system_metrics = self.last_system_metrics_by_host.get(&active_host_id);
        project_status_bar_with_context(
            &StatusBarInput {
                settings: effective_status_bar,
                telemetry,
                usage: usage_state,
                now_epoch_secs: usage_now_epoch_secs,
                keep_alive_enabled: self.keep_alive.is_enabled(),
                active_host_label,
                system_metrics,
            },
            agy_context,
        )
    }

    /// Renders the Bottom Status Bar inside `StatusBarPanelView` for `AnyView::cached` isolation.
    fn render_status_bar_panel_view(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.build_status_bar_view() {
            Some(view) => render_status_bar(&view, self.theme_colors, cx).into_any_element(),
            None => div().into_any_element(),
        }
    }

    /// Toggles inline animated Buddy sprites (`PanelSlot::BuddiesSliver`) inside the Left Sidebar.
    pub(crate) fn toggle_buddies_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.runtime.toggle_panel(PanelSlot::BuddiesSliver) {
            Ok(_) => {
                self.last_error = None;
                self.buddy_picker = None;
                self.focus_handle.focus(window);
                self.reschedule_deadline_timer(cx);
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }
}

/// Pure outcome of a live theme update separating in-memory token changes from persisted `settings.json` changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResolvedThemeTransition {
    /// Active `ThemePreset` after applying the update.
    preset: ThemePreset,
    /// Active custom Needs-Attention override after applying the update (`None` = palette default).
    attention_color: Option<u32>,
    /// Fully resolved live `ThemeColors` palette.
    colors: ThemeColors,
    /// `true` when persisted fields (`preset` or `attention_color`) changed and require writing `settings.json`.
    settings_changed: bool,
}

/// Pure transition computing the next live theme state when Settings, Command Palette,
/// or `ControlCommand::SetTheme` mutates theme state, returning `None` on no-op updates (`RULE-024`, `RULE-027`).
fn resolve_next_theme_state(
    current_preset: ThemePreset,
    current_attention_color: Option<u32>,
    current_colors: ThemeColors,
    next_preset: Option<ThemePreset>,
    next_attention_color: Option<Option<u32>>,
    overrides: Option<&ThemeOverrides>,
) -> Option<ResolvedThemeTransition> {
    let resolved_preset = next_preset.unwrap_or(current_preset);
    let resolved_attention = next_attention_color.unwrap_or(current_attention_color);
    let mut next_colors = if next_preset.is_some() || next_attention_color.is_some() {
        ThemeColors::resolve(resolved_preset, resolved_attention)
    } else {
        current_colors
    };
    if let Some(token_overrides) = overrides {
        next_colors = next_colors.with_overrides(token_overrides);
    }
    let settings_changed =
        current_preset != resolved_preset || current_attention_color != resolved_attention;
    let changed = settings_changed || current_colors != next_colors;
    changed.then_some(ResolvedThemeTransition {
        preset: resolved_preset,
        attention_color: resolved_attention,
        colors: next_colors,
        settings_changed,
    })
}

/// Formats a Command Palette Session item's `(subtitle, keywords)` without emitting `"needs input"` text (`RULE-027`).
fn format_command_palette_session_meta(
    host_id: &str,
    status: SessionStatus,
    cwd: Option<&str>,
) -> (String, String) {
    let mut subtitle_parts = Vec::with_capacity(3);
    subtitle_parts.push(host_id);
    if let Some(status_label) = crate::theme::session_status_label(status) {
        subtitle_parts.push(status_label);
    }
    if let Some(dir) = cwd {
        subtitle_parts.push(dir);
    }
    let subtitle = subtitle_parts.join(" · ");
    let keywords = match crate::theme::session_status_label(status) {
        Some(status_label) => format!("session {host_id} {status_label}"),
        None => format!("session {host_id} attention waiting"),
    };
    (subtitle, keywords)
}

impl Render for CockpitShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.pending_scoped_shell_notify = false;
        if self.main_window_id.is_none() {
            self.main_window_id = macos_window::cg_window_id_from_window(window);
        }
        if self.pending_terminal_focus {
            self.pending_terminal_focus = false;
            self.focus_handle.focus(window);
        }
        let colors = self.theme_colors;
        let now_ms = self.elapsed_ms();
        if self.sync_last_error_toast(now_ms) {
            self.reschedule_deadline_timer_if_sooner(cx);
        }
        let mut modal_finished_closing = false;
        if self.kanban_modal.is_animating() {
            let transitioned = if self.window_is_active {
                self.kanban_modal.advance(now_ms)
            } else {
                self.kanban_modal.snap_on_blur()
            };
            if transitioned && !self.kanban_modal.is_visible() {
                modal_finished_closing = true;
            }
        }
        if self.ticket_detail_modal.is_animating() {
            let transitioned = if self.window_is_active {
                self.ticket_detail_modal.advance(now_ms)
            } else {
                self.ticket_detail_modal.snap_on_blur()
            };
            if transitioned && !self.ticket_detail_modal.is_visible() {
                modal_finished_closing = true;
            }
        }
        if (self.kanban_modal.is_animating() || self.ticket_detail_modal.is_animating())
            && self.window_is_active
        {
            window.request_animation_frame();
        }
        if let Some(modal) = self.close_confirm_modal.as_ref()
            && self
                .runtime
                .controller()
                .session(modal.session_id)
                .is_none()
        {
            self.close_confirm_modal = None;
            modal_finished_closing = true;
        }
        self.sync_modal_webview_occlusion();
        if modal_finished_closing {
            self.reschedule_deadline_timer(cx);
        }
        let ambient_visible = self.ambient_sliver.is_visible();
        if !ambient_visible {
            for retired in self.ambient_sliver.drain_droppable_frames() {
                cx.drop_image(retired, Some(window));
            }
        }
        let controller = self.runtime.controller();
        let sidebar_width_px = self.current_sidebar_width_px();
        let active_right_tab = controller.active_right_drawer_tab();
        let viewport_size = window.viewport_size();
        let viewport_width_px = f32::from(viewport_size.width);
        let active_session_id = controller.active_session_id();
        let sidebar_context_menu =
            self.sidebar_context_menu
                .clone()
                .filter(|(target, _)| match target {
                    SidebarContextMenuTarget::PanelBackground => true,
                    SidebarContextMenuTarget::Session(session_id) => {
                        controller.session(*session_id).is_some()
                    }
                    SidebarContextMenuTarget::Folder(folder_id) => {
                        controller.folder(folder_id).is_some()
                    }
                });
        let active_buddy_picker = self
            .buddy_picker
            .as_ref()
            .filter(|picker| controller.session(picker.session_id).is_some())
            .cloned();
        let is_resizing_right_drawer = self.right_drawer_resize.is_dragging();
        let resize_drag_capture = is_resizing_right_drawer.then(|| {
            let move_entity = cx.entity().clone();
            let up_entity = cx.entity().clone();
            canvas(
                |_bounds, _window, _cx| {},
                move |_bounds, (), window, _cx| {
                    window.set_window_cursor_style(CursorStyle::ResizeColumn);
                    window.on_mouse_event({
                        let entity = move_entity.clone();
                        move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture {
                                entity.update(cx, |shell, cx| {
                                    shell.handle_resize_drag_mouse_move(event, window, cx);
                                });
                                cx.stop_propagation();
                            }
                        }
                    });
                    window.on_mouse_event({
                        let entity = up_entity.clone();
                        move |event: &MouseUpEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture && event.button == MouseButton::Left
                            {
                                entity.update(cx, |shell, cx| {
                                    shell.handle_root_mouse_up(event, window, cx);
                                });
                                cx.stop_propagation();
                            }
                        }
                    });
                },
            )
            .absolute()
            .size_0()
        });
        let active_sidebar_drag = self
            .sidebar_drag
            .as_ref()
            .filter(|drag| is_sidebar_drag_valid(controller, drag));
        let sidebar_drag_capture = active_sidebar_drag.map(|drag| {
            let move_entity = cx.entity().clone();
            let up_entity = cx.entity().clone();
            let show_grab_cursor = drag.is_dragging;
            canvas(
                |_bounds, _window, _cx| {},
                move |_bounds, (), window, _cx| {
                    if show_grab_cursor {
                        window.set_window_cursor_style(CursorStyle::ClosedHand);
                    }
                    window.on_mouse_event({
                        let entity = move_entity.clone();
                        move |event: &MouseMoveEvent, phase, _window, cx| {
                            if phase == DispatchPhase::Capture {
                                let consumed = entity.update(cx, |shell, cx| {
                                    shell.handle_sidebar_drag_mouse_move(event, cx)
                                });
                                if consumed {
                                    cx.stop_propagation();
                                }
                            }
                        }
                    });
                    window.on_mouse_event({
                        let entity = up_entity.clone();
                        move |event: &MouseUpEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture && event.button == MouseButton::Left
                            {
                                let consumed = entity.update(cx, |shell, cx| {
                                    shell.handle_sidebar_drag_mouse_up(event, window, cx)
                                });
                                if consumed {
                                    cx.stop_propagation();
                                }
                            }
                        }
                    });
                },
            )
            .absolute()
            .size_0()
        });
        let sidebar_cached_style = StyleRefinement::default()
            .flex_shrink_0()
            .w(px(sidebar_width_px))
            .h_full();
        let sidebar_panel = AnyView::from(self.sidebar_view.clone()).cached(sidebar_cached_style);
        let terminal_cached_style = StyleRefinement::default()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0();
        let terminal_panel =
            AnyView::from(self.terminal_view.clone()).cached(terminal_cached_style);
        let ambient_panel = ambient_visible.then(|| {
            let ambient_cached_style = StyleRefinement::default()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(crate::theme::AMBIENT_SLIVER_HEIGHT_PX));
            AnyView::from(self.ambient_view.clone()).cached(ambient_cached_style)
        });
        let ambient_popover_overlay = self.ambient_sliver.is_picker_open().then(|| {
            let custom_ambients: Vec<(&str, &str)> = self
                .assets
                .ambients()
                .values()
                .map(|spec| (spec.id.as_str(), spec.label.as_str()))
                .collect();
            render_ambient_style_popover_overlay(&self.ambient_sliver, &custom_ambients, colors, cx)
        });
        let right_layout = resolve_right_drawer_layout_widths(
            &self.right_drawer_resize,
            active_right_tab,
            viewport_width_px,
            sidebar_width_px,
        );
        let right_drawer_open = right_layout.open_drawer_width_px.is_some();
        let right_drawer_panel = right_drawer_open.then(|| {
            let right_drawer_cached_style = StyleRefinement::default()
                .flex_shrink_0()
                .w(px(right_layout.rendered_panel_width_px))
                .h_full()
                .min_h_0();
            AnyView::from(self.right_drawer_view.clone()).cached(right_drawer_cached_style)
        });
        let buddy_picker_overlay = active_buddy_picker.map(|picker| {
            let custom_buddy_list: Vec<Arc<CustomBuddyCharacter>> =
                self.custom_buddy_characters.values().cloned().collect();
            render_buddy_character_picker(
                controller,
                &mut self.buddies,
                &custom_buddy_list,
                &self.local_buddy_packs,
                picker,
                now_ms,
                BuddyCharacterPickerViewport {
                    width_px: viewport_width_px,
                    height_px: f32::from(viewport_size.height),
                    sidebar_width_px,
                    ambient_visible,
                    artifact_right_inset_px: right_layout.artifact_right_inset_px,
                },
                colors,
                cx,
            )
        });

        let modal_viewport = ZoomModalViewport {
            width_px: viewport_width_px,
            height_px: f32::from(viewport_size.height),
            right_drawer_width_px: right_layout.open_drawer_width_px,
        };
        let kanban_visible = self.kanban_modal.is_visible();
        let kanban_modal_overlay = kanban_visible.then(|| {
            render_tickets_kanban_modal(
                controller,
                &mut self.tickets,
                &mut self.buddies,
                self.kanban_modal,
                modal_viewport,
                now_ms,
                colors,
                window,
                cx,
            )
        });
        let ticket_detail_modal_overlay = self.ticket_detail_modal.is_visible().then(|| {
            render_ticket_detail_modal(
                controller,
                &self.tickets,
                &mut self.buddies,
                &self.ticket_detail_modal,
                modal_viewport,
                kanban_visible,
                now_ms,
                colors,
                window,
                cx,
            )
        });
        let runbook_popover_overlay = render_runbook_step_popover(
            &self.tickets,
            RunbookPopoverViewport {
                width_px: viewport_width_px,
                height_px: f32::from(viewport_size.height),
                ambient_visible,
            },
            colors,
            cx,
        );

        let status_bar_visible = self.build_status_bar_view().is_some();
        let status_bar_element = status_bar_visible.then(|| {
            let status_bar_cached_style = StyleRefinement::default()
                .flex_shrink_0()
                .w_full()
                .h(px(STATUS_BAR_HEIGHT_PX));
            AnyView::from(self.status_bar_view.clone()).cached(status_bar_cached_style)
        });

        let toast_bottom_inset_px =
            resolve_toast_bottom_inset_px(status_bar_visible, right_drawer_open);
        let toast_overlay = render_toast_overlay(
            self.toasts.toasts(),
            &self.app_settings.notifications,
            toast_bottom_inset_px,
            colors,
            cx,
        );

        div()
            .id("owo-mux-root")
            .relative()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::handle_reset_layout))
            .on_action(cx.listener(Self::handle_toggle_command_palette))
            .on_action(cx.listener(Self::handle_toggle_tickets_kanban))
            .on_action(cx.listener(Self::handle_toggle_system_monitor))
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_modifiers_changed(cx.listener(Self::handle_modifiers_changed))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, _window, cx| {
                    shell.runtime.cancel_pending_prompt_edits();
                    let mut changed = false;
                    if shell.ambient_sliver.set_picker_open(false) {
                        changed = true;
                    }
                    if shell.terminal_selection.dismiss_context_menu() {
                        changed = true;
                    }
                    if shell.sidebar_rename.take().is_some() {
                        changed = true;
                    }
                    if shell.sidebar_context_menu.take().is_some() {
                        changed = true;
                    }
                    if shell.buddy_picker.take().is_some() {
                        changed = true;
                    }
                    if shell.sidebar_drag.take().is_some() {
                        changed = true;
                    }
                    if shell.tickets.dismiss_runbook_popover() {
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|shell, _, _window, cx| {
                    shell.runtime.cancel_pending_prompt_edits();
                    let mut changed = false;
                    if shell.terminal_selection.dismiss_context_menu() {
                        changed = true;
                    }
                    if shell.sidebar_rename.take().is_some() {
                        changed = true;
                    }
                    if shell.sidebar_context_menu.take().is_some() {
                        changed = true;
                    }
                    if shell.buddy_picker.take().is_some() {
                        changed = true;
                    }
                    if shell.sidebar_drag.take().is_some() {
                        changed = true;
                    }
                    if shell.ambient_sliver.set_picker_open(false) {
                        changed = true;
                    }
                    if shell.tickets.dismiss_runbook_popover() {
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(Self::handle_root_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_root_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::handle_root_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::handle_root_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::handle_root_mouse_up))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::handle_root_mouse_up))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::handle_root_mouse_up))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(colors.bg_window))
            .text_color(rgb(colors.text_primary))
            .child(
                div()
                    .id("owo-mux-workspace")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .child(sidebar_panel)
                    .child(
                        div()
                            .id("center-column")
                            .relative()
                            .overflow_hidden()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .when(ambient_visible, |el| {
                                el.child(
                                    div()
                                        .id("ambient-sliver-spacer")
                                        .flex_shrink_0()
                                        .w_full()
                                        .h(px(crate::theme::AMBIENT_SLIVER_HEIGHT_PX)),
                                )
                            })
                            .child(terminal_panel)
                            .when_some(status_bar_element, |el, bar| el.child(bar))
                            .when_some(ambient_panel, |el, sliver| el.child(sliver))
                            .when_some(ambient_popover_overlay, |el, popover| el.child(popover)),
                    )
                    .when_some(right_drawer_panel, |el, panel| el.child(panel)),
            )
            .when_some(buddy_picker_overlay, |el, picker| el.child(picker))
            .when_some(
                self.terminal_selection.context_menu_for(active_session_id),
                |el, menu_state| {
                    el.child(self.render_terminal_context_menu(menu_state, viewport_size, cx))
                },
            )
            .when_some(sidebar_context_menu, |el, (target, click_pos)| {
                el.child(self.render_sidebar_context_menu(target, click_pos, viewport_size, cx))
            })
            .when_some(kanban_modal_overlay, |el, modal| el.child(modal))
            .when_some(ticket_detail_modal_overlay, |el, modal| el.child(modal))
            .when_some(runbook_popover_overlay, |el, popover| el.child(popover))
            .when_some(self.command_palette.as_ref(), |el, palette| {
                el.child(render_command_palette(
                    palette,
                    viewport_width_px,
                    f32::from(viewport_size.height),
                    colors,
                    cx,
                ))
            })
            .when_some(self.session_tracker.as_ref(), |el, tracker| {
                el.child(render_session_tracker(
                    tracker,
                    viewport_width_px,
                    f32::from(viewport_size.height),
                    colors,
                    cx,
                ))
            })
            .when_some(self.close_confirm_modal.as_ref(), |el, modal| {
                el.child(render_close_session_confirm_modal(
                    modal,
                    viewport_width_px,
                    colors,
                    cx,
                ))
            })
            .when_some(self.system_monitor.as_ref(), |el, monitor| {
                let connection_statuses = self.build_host_connection_statuses();
                let monitor_hosts: Vec<MonitorHostPill> = controller
                    .hosts()
                    .iter()
                    .map(|host| {
                        let status = connection_statuses.get(&host.id).cloned().unwrap_or(
                            if matches!(host.kind, HostKind::Local) {
                                HostConnectionStatus::Local
                            } else {
                                HostConnectionStatus::Disconnected
                            },
                        );
                        MonitorHostPill {
                            id: host.id.clone(),
                            label: host.label.clone(),
                            connection_status: status,
                        }
                    })
                    .collect();
                let keep_alive_summary = self
                    .keep_alive
                    .summary(controller.hosts(), controller.sessions());
                let keep_alive_awake_secs = self
                    .keep_alive_enabled_since
                    .map(|since| since.elapsed().as_secs());
                el.child(render_system_monitor_modal(
                    SystemMonitorRenderProps {
                        state: monitor,
                        hosts: &monitor_hosts,
                        keep_alive_summary: &keep_alive_summary,
                        keep_alive_awake_secs,
                        viewport_width_px,
                        viewport_height_px: f32::from(viewport_size.height),
                    },
                    colors,
                    cx,
                ))
            })
            .when_some(toast_overlay, |el, overlay| el.child(overlay))
            .when_some(resize_drag_capture, |el, capture| el.child(capture))
            .when_some(sidebar_drag_capture, |el, capture| el.child(capture))
    }
}

impl Drop for CockpitShell {
    fn drop(&mut self) {
        if !self.persisted_on_shutdown {
            self.persist_sessions_now();
        }
        self.persistence_worker.flush_and_join();
        if let Some(bridge) = self.terminal_bridge.as_mut() {
            bridge.shutdown_and_join();
        }
        self.shutdown_sessions();
        self.cleanup_remote_artifact_cache();
    }
}

/// Removes and returns the persisted `(saved_slot, metadata)` entry matching `(host_id, tmux_pane_id)`, if present.
fn take_matching_indexed_persisted_remote(
    pending_remote: &mut Vec<(usize, PersistedSession)>,
    host_id: &HostId,
    tmux_pane_id: &str,
) -> Option<(usize, PersistedSession)> {
    let position = pending_remote.iter().position(|(_, entry)| {
        &entry.host_id == host_id && entry.tmux_pane_id.as_deref() == Some(tmux_pane_id)
    })?;
    Some(pending_remote.remove(position))
}

/// Consumes the first pre-#56 legacy local persisted entry (`tmux_pane_id: None`) so upgrading to local `tmux` preserves saved tab metadata and slot order.
fn take_first_legacy_local_persisted(
    pending_persisted: &mut Vec<(usize, PersistedSession)>,
    local_host_id: &HostId,
) -> Option<(usize, PersistedSession)> {
    let position = pending_persisted
        .iter()
        .position(|(_, entry)| &entry.host_id == local_host_id && entry.tmux_pane_id.is_none())?;
    Some(pending_persisted.remove(position))
}

/// Orders discovered `tmux` panes to match their saved `sessions.json` slot indices, keeping unmatched panes stably afterward.
fn sort_discovered_panes_by_persisted_order(
    discovered: &mut [DiscoveredRemotePane],
    pending_persisted: &[(usize, PersistedSession)],
) {
    discovered.sort_by_key(|pane| {
        pending_persisted
            .iter()
            .find(|(_, saved)| {
                saved.host_id == pane.host_id
                    && saved.tmux_pane_id.as_deref() == Some(pane.pane.pane_id.as_str())
            })
            .map_or(usize::MAX, |(saved_slot, _)| *saved_slot)
    });
}

/// Resolves the Sidebar title for an adopted `tmux` pane, honoring persisted titles and clean local window names.
fn resolve_adopted_pane_title(
    pane: &DiscoveredRemotePane,
    local_host_id: &HostId,
    matched_persisted: Option<&PersistedSession>,
) -> String {
    if let Some(saved) = matched_persisted {
        return saved.title.clone();
    }
    if &pane.host_id == local_host_id {
        let window_name = pane.pane.window_name.trim();
        if !window_name.is_empty() {
            return window_name.to_string();
        }
        return default_shell_label();
    }
    pane.display_title()
}

/// Returns `true` once every configured persistent `tmux` Host has completed initial `list-panes` pane adoption.
fn are_all_tmux_hosts_synced(
    configured_tmux_hosts: &[HostId],
    adopted_synced_hosts: &HashSet<HostId>,
) -> bool {
    configured_tmux_hosts
        .iter()
        .all(|host_id| adopted_synced_hosts.contains(host_id))
}

/// Attaches durable `"tmux_pane_id"` (`String` or `Null`) onto a serialized Session JSON object.
fn attach_tmux_pane_id_to_session_object(payload: &mut JsonValue, tmux_pane_id: Option<String>) {
    if let JsonValue::Object(map) = payload {
        map.insert(
            "tmux_pane_id".into(),
            match tmux_pane_id {
                Some(pane_id) => JsonValue::String(pane_id),
                None => JsonValue::Null,
            },
        );
    }
}

/// Attaches durable `"tmux_pane_id"` onto each Session entry inside a `list_sessions` JSON payload.
fn attach_tmux_pane_ids_to_session_list<F>(payload: &mut JsonValue, lookup: F)
where
    F: Fn(SessionId) -> Option<String>,
{
    let JsonValue::Object(root) = payload else {
        return;
    };
    let Some(JsonValue::Array(sessions)) = root.get_mut("sessions") else {
        return;
    };
    for entry in sessions {
        let session_id = entry
            .as_object()
            .and_then(|map| map.get("session_id"))
            .and_then(JsonValue::as_u64)
            .map(SessionId::new);
        let pane_id = session_id.and_then(&lookup);
        attach_tmux_pane_id_to_session_object(entry, pane_id);
    }
}

/// Picks trimmed `working_directory` for `Cmd+C` copy on Session Tracker / `Cmd+K` history items, falling back to `title` (`RULE-027`).
fn copy_text_for_history_target(working_directory: Option<&str>, title: &str) -> String {
    working_directory
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
        .unwrap_or(title)
        .to_string()
}

/// Loads persisted closed-session history on startup, falling back to an empty `SessionHistory` on missing or corrupt files
/// and disabling overwrite when an `UnsupportedVersion` file is encountered so downgrades never clobber newer data.
fn restore_startup_session_history(session_history_path: Option<&Path>) -> (SessionHistory, bool) {
    let Some(path) = session_history_path else {
        return (SessionHistory::new(), true);
    };
    match load_session_history(path) {
        Ok(Some(history)) => (history, true),
        Ok(None) => (SessionHistory::new(), true),
        Err(err @ SessionHistoryError::UnsupportedVersion(_)) => {
            eprintln!(
                "owo-mux refusing to overwrite newer session history ({}): {err}",
                path.display()
            );
            (SessionHistory::new(), false)
        }
        Err(err) => {
            eprintln!(
                "owo-mux failed to load session history ({}): {err}; starting with empty history",
                path.display()
            );
            (SessionHistory::new(), true)
        }
    }
}

/// Startup Session restoration outcome returned by `restore_startup_sessions`.
struct RestoredStartupSessions {
    /// Persisted local/remote `tmux` metadata paired with original `sessions.json` slot indices waiting for adoption.
    pending_remote_sessions: Vec<(usize, PersistedSession)>,
    /// Original `sessions.json` slot indices for synchronously restored live local Sessions.
    live_saved_session_slots: HashMap<SessionId, usize>,
    /// Next numeric suffix counter for newly spawned default Session labels.
    next_session_label_number: u64,
    /// Restored Left Sessions Sidebar display mode (`Expanded` or `Condensed`).
    sidebar_mode: SidebarMode,
    /// Per-Host sets of remote `tmux` pane IDs explicitly dismissed by the user.
    dismissed_remote_panes: BTreeMap<HostId, BTreeSet<String>>,
    /// Remote Hosts that already have a saved session roster or dismissed panes in `sessions.json`.
    saved_remote_roster_hosts: HashSet<HostId>,
    /// `true` when startup deferred spawning a fallback local shell until configured `tmux` Hosts settle.
    startup_fallback_shell_pending: bool,
    /// Restored `(session_id, custom_buddy_id)` pairs applied after `restore_startup_sessions`.
    restored_custom_buddies: Vec<(SessionId, String)>,
}

/// Determines whether local persistent `tmux` should eagerly bootstrap an empty `owo-mux-local`
/// session when no local session is already running.
///
/// Returns `false` when `sessions.json` has zero saved local Sessions and either saved remote Sessions
/// or adopting remote Hosts are configured, preventing a spurious local `zsh` pane on restart.
fn should_bootstrap_local_tmux_session(
    loaded_sessions_state: Option<&PersistedSessionsState>,
    local_host_id: &HostId,
    registered_remote_hosts: &HashSet<HostId>,
    has_adopting_remote_hosts: bool,
) -> bool {
    let has_saved_local = loaded_sessions_state.is_some_and(|state| {
        state
            .sessions
            .iter()
            .any(|entry| &entry.host_id == local_host_id)
    });
    if has_saved_local {
        return true;
    }
    let has_saved_remote = loaded_sessions_state.is_some_and(|state| {
        state.sessions.iter().any(|entry| {
            &entry.host_id != local_host_id
                && entry.tmux_pane_id.is_some()
                && registered_remote_hosts.contains(&entry.host_id)
        })
    });
    !has_saved_remote && !has_adopting_remote_hosts
}

/// Advances `next_label_number` so it always stays strictly above `session_count` (`RULE-027`).
fn bump_next_session_label_number(next_label_number: &mut u64, session_count: usize) {
    let next_after = u64::try_from(session_count)
        .ok()
        .and_then(|count| count.checked_add(1))
        .unwrap_or(*next_label_number);
    *next_label_number = (*next_label_number).max(next_after);
}

/// Loads `sessions.json` once at startup, logging read/parse errors instead of silently swallowing them (`RULE-025`).
fn load_startup_sessions_state(
    sessions_state_path: Option<&Path>,
) -> Option<PersistedSessionsState> {
    match sessions_state_path {
        Some(path) => match load_sessions_state(path) {
            Ok(state) => state,
            Err(err) => {
                eprintln!(
                    "owo-mux failed to load persisted sessions ({}): {err}; starting default session",
                    path.display()
                );
                None
            }
        },
        None => {
            eprintln!("owo-mux HOME environment variable unset; session persistence disabled");
            None
        }
    }
}

/// Records a closed remote `tmux` pane: marks its Host as managed and, for adopted (still-live
/// detached) panes, persists the pane ID in `dismissed_remote_panes` and retains it in
/// `unadopted_remote_panes` for on-demand re-attach.
fn record_closed_remote_pane(
    local_host_id: &HostId,
    closed_pane_info: Option<(DiscoveredRemotePane, bool)>,
    dismissed_remote_panes: &mut BTreeMap<HostId, BTreeSet<String>>,
    saved_remote_roster_hosts: &mut HashSet<HostId>,
    unadopted_remote_panes: &mut Vec<DiscoveredRemotePane>,
) {
    let Some((pane_info, adopted)) = closed_pane_info else {
        return;
    };
    if &pane_info.host_id == local_host_id {
        return;
    }
    saved_remote_roster_hosts.insert(pane_info.host_id.clone());
    if adopted {
        record_dismissed_remote_pane(
            dismissed_remote_panes,
            pane_info.host_id.clone(),
            pane_info.pane.pane_id.clone(),
        );
        if !pane_info.pane.is_dead {
            upsert_discovered_pane(unadopted_remote_panes, pane_info);
        }
    }
}

/// Synchronizes `unadopted_remote_panes` for synced remote Hosts against live unattached panes reported by backends.
fn sync_unadopted_remote_panes_from_backend(
    unadopted: &mut Vec<DiscoveredRemotePane>,
    synced_remote_hosts: &HashSet<HostId>,
    attached_panes: &HashSet<(HostId, String)>,
    pending_remote_sessions: &[(usize, PersistedSession)],
    backend_unattached: Vec<DiscoveredRemotePane>,
) {
    unadopted.retain(|pane| {
        !synced_remote_hosts.contains(&pane.host_id)
            && !attached_panes.contains(&(pane.host_id.clone(), pane.pane.pane_id.clone()))
    });
    for pane in backend_unattached {
        if !synced_remote_hosts.contains(&pane.host_id) {
            continue;
        }
        if attached_panes.contains(&(pane.host_id.clone(), pane.pane.pane_id.clone())) {
            continue;
        }
        let is_pending = pending_remote_sessions.iter().any(|(_, entry)| {
            entry.host_id == pane.host_id
                && entry.tmux_pane_id.as_deref() == Some(pane.pane.pane_id.as_str())
        });
        if is_pending {
            continue;
        }
        upsert_discovered_pane(unadopted, pane);
    }
}

/// Outcome returned by `reconcile_discovered_panes_into_runtime`.
#[derive(Default)]
struct ReconcileDiscoveredOutcome {
    /// `true` when at least one discovered `tmux` pane was adopted into the runtime.
    adopted_any: bool,
    /// `true` when at least one stale pending entry was pruned after a Host completed initial sync.
    pruned_any: bool,
    /// `true` when an adopted Session restored a linked Ticket requiring Tickets Panel refresh.
    adopted_linked_ticket: bool,
    /// `true` when a deferred fallback local shell was spawned after all `tmux` Hosts settled empty.
    spawned_fallback_shell: bool,
    /// First non-fatal backend/runtime error observed during reconciliation, if any.
    first_error: Option<CoreError>,
    /// Restored `(session_id, custom_buddy_id)` pairs from adopted persisted `tmux` Sessions.
    restored_custom_buddies: Vec<(SessionId, String)>,
}

/// Drains discovered `tmux` panes, adopts eligible saved/local/first-seen panes in saved order,
/// keeps dismissed or unrelated remote panes in `unadopted_remote_panes`, prunes synced pending
/// entries, and spawns a fallback local shell once all configured `tmux` Hosts settle with zero sessions.
#[allow(clippy::too_many_arguments)]
fn reconcile_discovered_panes_into_runtime(
    runtime: &mut AppRuntime,
    buddies: &mut owo_mux_core::BuddyStateController,
    pending_remote_sessions: &mut Vec<(usize, PersistedSession)>,
    live_saved_session_slots: &mut HashMap<SessionId, usize>,
    user_reordered_sessions: bool,
    user_switched_session: bool,
    pruned_remote_hosts: &mut HashSet<HostId>,
    saved_remote_roster_hosts: &mut HashSet<HostId>,
    dismissed_remote_panes: &mut BTreeMap<HostId, BTreeSet<String>>,
    unadopted_remote_panes: &mut Vec<DiscoveredRemotePane>,
    startup_fallback_shell_pending: &mut bool,
    next_session_label_number: &mut u64,
) -> ReconcileDiscoveredOutcome {
    let mut outcome = ReconcileDiscoveredOutcome::default();
    let local_host_id = runtime.local_host_id().clone();
    let synced_tmux_hosts = runtime.session_backend().synced_tmux_host_ids();
    let mut discovered = runtime.session_backend_mut().drain_discovered_panes();
    sort_discovered_panes_by_persisted_order(&mut discovered, pending_remote_sessions);

    for pane in discovered {
        let matched_persisted = take_matching_indexed_persisted_remote(
            pending_remote_sessions,
            &pane.host_id,
            &pane.pane.pane_id,
        )
        .or_else(|| {
            if pane.host_id == local_host_id {
                take_first_legacy_local_persisted(pending_remote_sessions, &local_host_id)
            } else {
                None
            }
        });

        if pane.host_id != local_host_id
            && !should_auto_adopt_discovered_remote_pane(
                &pane.host_id,
                &pane.pane.pane_id,
                matched_persisted.is_some(),
                saved_remote_roster_hosts,
                dismissed_remote_panes,
            )
        {
            if !pane.pane.is_dead {
                upsert_discovered_pane(unadopted_remote_panes, pane);
            }
            continue;
        }

        let title = resolve_adopted_pane_title(
            &pane,
            &local_host_id,
            matched_persisted.as_ref().map(|(_, entry)| entry),
        );
        match runtime.adopt_session(&pane.host_id, title, pane.pane.working_directory.clone()) {
            Ok(session_id) => {
                let viewport = runtime.viewport_size();
                if let Err(err) = runtime
                    .session_backend_mut()
                    .adopt_pane(session_id, &pane, viewport)
                {
                    if let Some(saved) = matched_persisted {
                        pending_remote_sessions.push(saved);
                    }
                    if let Err(close_err) = runtime.close_session(session_id) {
                        eprintln!(
                            "owo-mux failed to roll back adopted session {session_id}: {close_err}"
                        );
                    }
                    if outcome.first_error.is_none() {
                        outcome.first_error = Some(err);
                    }
                } else {
                    unadopted_remote_panes.retain(|entry| {
                        !(entry.host_id == pane.host_id && entry.pane.pane_id == pane.pane.pane_id)
                    });
                    if pane.host_id != local_host_id {
                        clear_dismissed_remote_pane(
                            dismissed_remote_panes,
                            &pane.host_id,
                            &pane.pane.pane_id,
                        );
                    }
                    if let Some((saved_slot, saved)) = matched_persisted {
                        if let Some(pane_title) = pane.pane.pane_title.as_deref() {
                            runtime.seed_terminal_title_baseline(session_id, pane_title);
                        }
                        if !user_reordered_sessions {
                            if let Some(target_index) = persisted_adoption_target_index(
                                runtime.controller().sessions(),
                                session_id,
                                saved_slot,
                                live_saved_session_slots,
                            ) && let Err(reorder_err) =
                                runtime.reorder_session(session_id, target_index)
                            {
                                eprintln!(
                                    "owo-mux failed to restore saved order for adopted session {session_id}: {reorder_err}"
                                );
                            }
                            live_saved_session_slots.insert(session_id, saved_slot);
                        }
                        if saved.linked_ticket_id.is_some() {
                            outcome.adopted_linked_ticket = true;
                        }
                        if let Err(meta_err) =
                            apply_restored_session_metadata(runtime, buddies, session_id, &saved)
                        {
                            eprintln!(
                                "owo-mux failed to restore metadata for remote session {session_id}: {meta_err}"
                            );
                        }
                        if let Some(custom_id) = saved.custom_buddy_id.clone() {
                            outcome
                                .restored_custom_buddies
                                .push((session_id, custom_id));
                        }
                        if saved.active
                            && !user_switched_session
                            && let Err(focus_err) = runtime.focus_session(session_id)
                        {
                            eprintln!(
                                "owo-mux failed to focus restored remote session {session_id}: {focus_err}"
                            );
                        }
                    }
                    outcome.adopted_any = true;
                }
            }
            Err(err) => {
                if let Some(saved) = matched_persisted {
                    pending_remote_sessions.push(saved);
                }
                if outcome.first_error.is_none() {
                    outcome.first_error = Some(err);
                }
            }
        }
    }

    let mut newly_synced_remote_host = false;
    for host_id in synced_tmux_hosts {
        if pruned_remote_hosts.insert(host_id.clone()) {
            if host_id != local_host_id {
                saved_remote_roster_hosts.insert(host_id.clone());
                newly_synced_remote_host = true;
            }
            let before_len = pending_remote_sessions.len();
            pending_remote_sessions.retain(|(_, entry)| entry.host_id != host_id);
            if pending_remote_sessions.len() != before_len {
                outcome.pruned_any = true;
            }
        }
    }

    let backend_unattached_dirty = runtime.session_backend().take_remote_unattached_dirty();
    if outcome.adopted_any
        || outcome.pruned_any
        || newly_synced_remote_host
        || backend_unattached_dirty
    {
        let synced_remote_hosts: HashSet<HostId> = pruned_remote_hosts
            .iter()
            .filter(|host_id| *host_id != &local_host_id)
            .cloned()
            .collect();
        if !synced_remote_hosts.is_empty() {
            let attached_panes: HashSet<(HostId, String)> = runtime
                .controller()
                .sessions()
                .iter()
                .filter_map(|session| {
                    let pane_id = runtime.session_backend().session_tmux_pane_id(session.id)?;
                    Some((session.host_id.clone(), pane_id))
                })
                .collect();
            let backend_unattached = runtime.session_backend().remote_unattached_live_panes();
            sync_unadopted_remote_panes_from_backend(
                unadopted_remote_panes,
                &synced_remote_hosts,
                &attached_panes,
                pending_remote_sessions,
                backend_unattached,
            );
        }
    }

    if !runtime.controller().sessions().is_empty() {
        *startup_fallback_shell_pending = false;
    } else if *startup_fallback_shell_pending
        && runtime
            .session_backend()
            .are_all_tmux_hosts_settled(pruned_remote_hosts)
    {
        *startup_fallback_shell_pending = false;
        let initial_title = default_shell_label();
        match runtime.spawn_local_session(initial_title, None) {
            Ok(_) => {
                outcome.spawned_fallback_shell = true;
            }
            Err(err) => {
                if outcome.first_error.is_none() {
                    outcome.first_error = Some(err);
                }
            }
        }
    }

    if outcome.adopted_any || outcome.spawned_fallback_shell {
        bump_next_session_label_number(
            next_session_label_number,
            runtime.controller().sessions().len(),
        );
    }

    outcome
}

/// Attaches a live remote `tmux` pane from `unadopted_remote_panes` into `runtime`, clearing it from
/// `dismissed_remote_panes` and rolling back both collections cleanly if backend adoption fails (`PROG-064`).
fn attach_unadopted_remote_pane_in_runtime(
    runtime: &mut AppRuntime,
    unadopted_remote_panes: &mut Vec<DiscoveredRemotePane>,
    dismissed_remote_panes: &mut BTreeMap<HostId, BTreeSet<String>>,
    host_id: &HostId,
    pane_id: &str,
) -> Result<SessionId, CoreError> {
    let position = unadopted_remote_panes
        .iter()
        .position(|entry| &entry.host_id == host_id && entry.pane.pane_id == pane_id)
        .ok_or_else(|| {
            CoreError::backend(
                "attach unadopted remote pane",
                format!("remote pane {pane_id} on host {host_id} is not available"),
            )
        })?;
    let pane = unadopted_remote_panes.remove(position);
    let title = pane.display_title();
    let session_id =
        match runtime.adopt_session(&pane.host_id, title, pane.pane.working_directory.clone()) {
            Ok(id) => id,
            Err(err) => {
                unadopted_remote_panes.insert(position, pane);
                return Err(err);
            }
        };
    let viewport = runtime.viewport_size();
    if let Err(err) = runtime
        .session_backend_mut()
        .adopt_pane(session_id, &pane, viewport)
    {
        if let Err(close_err) = runtime.close_session(session_id) {
            eprintln!(
                "owo-mux failed to roll back attached remote session {session_id}: {close_err}"
            );
        }
        unadopted_remote_panes.insert(position, pane);
        return Err(err);
    }
    clear_dismissed_remote_pane(dismissed_remote_panes, host_id, pane_id);
    Ok(session_id)
}

/// Borrowed startup configuration inputs passed to `restore_startup_sessions`.
struct StartupRestoreOptions<'a> {
    /// User `$HOME` directory used to validate and fall back persisted working directories.
    home_dir: Option<&'a str>,
    /// Preferred Sidebar display mode from `settings.json` when no `sessions.json` exists yet.
    default_sidebar_mode: SidebarMode,
    /// Validated `[agents.*]` registry used to restore local Sessions launched from agent profiles.
    agents: &'a AgentRegistry,
    /// Whether opt-in `skip_permissions_flag` is prepended when restoring configured agent profiles.
    dangerously_skip_permissions: bool,
}

/// Resolves `(canonical_profile_id, DispatchSpawnCommand)` for spawning or restoring a configured `[agents.<id>]`
/// profile through the shared login-shell `PATH`-bootstrapped wrapper (`RULE-024`, `RULE-027`).
fn resolve_agent_profile_spawn_command(
    agents: &AgentRegistry,
    profile_id: &str,
    dangerously_skip_permissions: bool,
    working_directory: Option<String>,
    host: &Host,
    login_shell: &str,
) -> Option<(String, DispatchSpawnCommand)> {
    let profile = agents.resolve_profile(profile_id)?;
    let args =
        agents.apply_skip_permissions_flag(&profile.id, Vec::new(), dangerously_skip_permissions);
    let spawn = build_agent_spawn_command(
        &profile.command,
        &args,
        working_directory,
        host,
        login_shell,
    );
    Some((profile.id.clone(), spawn))
}

/// Restores persisted local Sessions and queues remote/local-tmux metadata for adoption, deferring fallback
/// shell spawning whenever saved remote Sessions or adopting remote Hosts are pending.
fn restore_startup_sessions(
    runtime: &mut AppRuntime,
    buddies: &mut BuddiesSliverState,
    loaded_state: Option<PersistedSessionsState>,
    options: StartupRestoreOptions<'_>,
    last_error: &mut Option<String>,
) -> RestoredStartupSessions {
    let StartupRestoreOptions {
        home_dir,
        default_sidebar_mode,
        agents,
        dangerously_skip_permissions,
    } = options;
    let uses_local_tmux = runtime.session_backend().uses_local_tmux();
    let has_adopting_remote_hosts = runtime.session_backend().has_adopting_remote_hosts();
    let mut pending_remote_sessions = Vec::new();
    let mut live_saved_session_slots = HashMap::new();
    let mut dismissed_remote_panes = BTreeMap::new();
    let mut saved_remote_roster_hosts = HashSet::new();
    let mut restored_local_count: u64 = 0;
    let mut pending_local_count: u64 = 0;
    let mut max_seen_label_number: u64 = 0;
    let mut restored_sidebar_mode = default_sidebar_mode;
    let mut restored_custom_buddies: Vec<(SessionId, String)> = Vec::new();

    if let Some(state) = loaded_state {
        restored_sidebar_mode = state.sidebar_mode;
        runtime.restore_folders(state.folders);
        let local_host_id = runtime.local_host_id().clone();
        let registered_host_ids: HashSet<HostId> = runtime
            .controller()
            .hosts()
            .iter()
            .map(|host| host.id.clone())
            .collect();
        for (host_id, panes) in state.dismissed_remote_panes {
            if host_id != local_host_id && !panes.is_empty() {
                if registered_host_ids.contains(&host_id) {
                    saved_remote_roster_hosts.insert(host_id.clone());
                }
                dismissed_remote_panes.insert(host_id, panes);
            }
        }
        let mut first_restored_local: Option<SessionId> = None;
        let mut active_restored_local: Option<SessionId> = None;

        for (saved_slot, entry) in state.sessions.into_iter().enumerate() {
            if let Some(label_num) = parse_trailing_session_number(&entry.title) {
                max_seen_label_number = max_seen_label_number.max(label_num);
            }
            if entry.host_id != local_host_id || uses_local_tmux {
                let keep_for_tmux_adoption = entry.tmux_pane_id.is_some()
                    || (uses_local_tmux && entry.host_id == local_host_id);
                if keep_for_tmux_adoption && registered_host_ids.contains(&entry.host_id) {
                    if entry.host_id == local_host_id {
                        if let Some(next_count) = pending_local_count.checked_add(1) {
                            pending_local_count = next_count;
                        }
                    } else {
                        saved_remote_roster_hosts.insert(entry.host_id.clone());
                    }
                    pending_remote_sessions.push((saved_slot, entry));
                }
                continue;
            }

            let resolved_dir = resolve_restored_working_directory(
                entry.working_directory.as_deref(),
                home_dir,
                Path::is_dir,
            );
            if let Some(saved_dir) = entry.working_directory.as_deref() {
                let expanded_saved =
                    resolve_restored_working_directory(Some(saved_dir), home_dir, |_| true);
                if expanded_saved != resolved_dir {
                    eprintln!(
                        "owo-mux persisted working directory `{saved_dir}` for `{}` no longer exists; falling back to HOME",
                        entry.title
                    );
                }
            }

            let login_shell = LocalPtySessionBackend::default_login_shell();
            let local_host = runtime
                .controller()
                .hosts()
                .iter()
                .find(|host| host.id == local_host_id)
                .cloned()
                .unwrap_or_else(|| Host::local(local_host_id.clone(), local_host_id.as_str()));
            let spawn_result = match entry.agent_profile.as_deref().and_then(|profile_id| {
                resolve_agent_profile_spawn_command(
                    agents,
                    profile_id,
                    dangerously_skip_permissions,
                    resolved_dir.clone(),
                    &local_host,
                    &login_shell,
                )
            }) {
                Some((_, spawn_command)) if spawn_command.program.is_some() => {
                    match runtime.spawn_session(
                        &local_host_id,
                        entry.title.clone(),
                        spawn_command.program,
                        spawn_command.args,
                        spawn_command.working_directory,
                    ) {
                        Ok(session_id) => Ok(session_id),
                        Err(err) => {
                            eprintln!(
                                "owo-mux failed to restore agent profile `{}` for `{}` ({err}); falling back to login shell",
                                entry.agent_profile.as_deref().unwrap_or_default(),
                                entry.title
                            );
                            runtime.spawn_local_session(entry.title.clone(), resolved_dir)
                        }
                    }
                }
                _ => runtime.spawn_local_session(entry.title.clone(), resolved_dir),
            };

            match spawn_result {
                Ok(session_id) => {
                    live_saved_session_slots.insert(session_id, saved_slot);
                    if let Some(next_count) = restored_local_count.checked_add(1) {
                        restored_local_count = next_count;
                    }
                    if first_restored_local.is_none() {
                        first_restored_local = Some(session_id);
                    }
                    if entry.active {
                        active_restored_local = Some(session_id);
                    }
                    if let Err(err) = apply_restored_session_metadata(
                        runtime,
                        &mut buddies.controller,
                        session_id,
                        &entry,
                    ) {
                        eprintln!(
                            "owo-mux failed to restore metadata for local session {session_id}: {err}"
                        );
                    }
                    if let Some(custom_id) = entry.custom_buddy_id.clone() {
                        restored_custom_buddies.push((session_id, custom_id));
                    }
                }
                Err(err) => {
                    eprintln!(
                        "owo-mux failed to restore local session `{}`: {err}",
                        entry.title
                    );
                    if last_error.is_none() {
                        *last_error = Some(err.to_string());
                    }
                }
            }
        }

        if let Some(target_focus) = active_restored_local.or(first_restored_local)
            && let Err(err) = runtime.focus_session(target_focus)
            && last_error.is_none()
        {
            *last_error = Some(err.to_string());
        }
    }

    let should_spawn_default_local = !uses_local_tmux
        && restored_local_count == 0
        && pending_remote_sessions.is_empty()
        && !has_adopting_remote_hosts;
    if should_spawn_default_local {
        let initial_title = default_shell_label();
        if let Err(err) = runtime.spawn_local_session(initial_title, None)
            && last_error.is_none()
        {
            *last_error = Some(err.to_string());
        }
    }
    let startup_fallback_shell_pending = !should_spawn_default_local
        && restored_local_count == 0
        && (!pending_remote_sessions.is_empty() || has_adopting_remote_hosts || uses_local_tmux);

    let highest_index = restored_local_count
        .max(pending_local_count)
        .max(max_seen_label_number);
    let next_label_number = highest_index
        .checked_add(1)
        .unwrap_or(highest_index)
        .max(INITIAL_SESSION_LABEL_NUMBER);
    RestoredStartupSessions {
        pending_remote_sessions,
        live_saved_session_slots,
        next_session_label_number: next_label_number,
        sidebar_mode: restored_sidebar_mode,
        dismissed_remote_panes,
        saved_remote_roster_hosts,
        startup_fallback_shell_pending,
        restored_custom_buddies,
    }
}

/// Extracts a trailing `#N` label suffix (for example `"zsh #4"` -> `Some(4)`) to prevent duplicate numbers after restore.
fn parse_trailing_session_number(title: &str) -> Option<u64> {
    let (_, suffix) = title.rsplit_once('#')?;
    let trimmed = suffix.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<u64>().ok()
}

/// Computes a deterministic hash fingerprint over every live Session's `(id, title, working_directory)`.
fn compute_sessions_cwd_hash(controller: &CockpitController) -> u64 {
    let mut hasher = DefaultHasher::new();
    for session in controller.sessions() {
        session.id.raw().hash(&mut hasher);
        session.title.as_str().hash(&mut hasher);
        session.working_directory.as_deref().hash(&mut hasher);
    }
    hasher.finish()
}

/// Extracts the executable basename from the user's login shell path, falling back to `"shell"`.
fn default_shell_label() -> String {
    let shell_path = LocalPtySessionBackend::default_login_shell();
    shell_path
        .rsplit('/')
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or("shell")
        .to_string()
}

/// Decodes a validated custom Buddy PNG frame into tightly packed RGBA8 bytes via `buddy_sprites::decode_rgba_png` (`RULE-027`).
fn decode_custom_buddy_png(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let buf = decode_rgba_png(bytes).map_err(|err| err.to_string())?;
    Ok((buf.width, buf.height, buf.rgba))
}

/// Decodes all visible local Buddy sprite packs from `assets` under `easter_egg_unlocked`, logging corrupt packs without failing startup (`RULE-025`).
fn decode_visible_local_buddy_packs(
    assets: &AssetRegistry,
    easter_egg_unlocked: bool,
) -> Vec<Arc<LocalBuddyPack>> {
    let mut decoded = Vec::new();
    for pack_asset in assets.visible_packs(easter_egg_unlocked) {
        match pack_asset.to_pack(decode_pack_strip_png) {
            Ok(pack) => decoded.push(pack),
            Err(err) => {
                eprintln!(
                    "owo-mux failed to decode local buddy pack `{}`: {err}",
                    pack_asset.id
                );
            }
        }
    }
    decoded
}

/// Resolves a Buddy character ID against standalone custom Buddies and unlocked local Buddy packs (`RULE-027`).
fn resolve_buddy_character_by_id(
    custom_buddies: &BTreeMap<String, Arc<CustomBuddyCharacter>>,
    local_packs: &[Arc<LocalBuddyPack>],
    id: &str,
) -> Option<Arc<CustomBuddyCharacter>> {
    if let Some(character) = custom_buddies.get(id) {
        return Some(Arc::clone(character));
    }
    for pack in local_packs {
        if let Some(character) = pack.character_by_id(id) {
            return Some(Arc::clone(character));
        }
    }
    None
}

/// Pure outcome of advancing the `"Choose Character"` 8-fast-click Easter egg state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EasterEggHeaderOutcome {
    /// Click streak progressed without reaching 8 consecutive fast clicks yet.
    InProgress,
    /// Click streak hit 8 fast clicks and flipped `app_settings.easter_egg_packs_unlocked` from `false` to `true`.
    NewlyUnlocked,
    /// Click streak hit 8 fast clicks while hidden packs were already unlocked (idempotent).
    AlreadyUnlocked,
}

/// Purely advances `tracker` at monotonic `now_ms` and flips `app_settings.easter_egg_packs_unlocked` once (`RULE-024`).
fn apply_easter_egg_click_state(
    tracker: &mut EasterEggClickTracker,
    app_settings: &mut AppSettings,
    now_ms: u64,
) -> EasterEggHeaderOutcome {
    match tracker.register_click(now_ms) {
        EasterEggClickOutcome::Progress { .. } => EasterEggHeaderOutcome::InProgress,
        EasterEggClickOutcome::Unlocked => {
            if app_settings.easter_egg_packs_unlocked {
                EasterEggHeaderOutcome::AlreadyUnlocked
            } else {
                app_settings.easter_egg_packs_unlocked = true;
                EasterEggHeaderOutcome::NewlyUnlocked
            }
        }
    }
}

/// Owned snapshot of one local or remote directory passed into background git repository discovery.
struct RepoDiscoveryTarget {
    /// Owning Host identifier used to scope `dir_repo_cache` entries and remote SSH probes.
    host_id: HostId,
    /// Host transport kind (`Local` or `RemoteSsh`) selecting local git vs SSH ControlPersist probing.
    host_kind: HostKind,
    /// Optional parsed `[[hosts]]` SSH settings required to reuse the ControlPersist socket on remote Hosts.
    remote_config: Option<RemoteHostConfig>,
    /// Decoded, trailing-slash-normalized filesystem path to probe on `host_id`.
    normalized_dir: String,
}

/// Resolves a single local or remote directory target consistently (`[repos]` config before git/SSH) on a `Utility` queue.
fn probe_repo_for_target(
    target: &RepoDiscoveryTarget,
    repo_paths: &BTreeMap<RepoSlug, String>,
) -> Result<Option<(RepoSlug, Option<String>)>, CoreError> {
    if let Some(configured) = match_configured_repo_for_dir(&target.normalized_dir, repo_paths) {
        let local_root = match target.host_kind {
            HostKind::Local => discover_git_repo_from_dir(&target.normalized_dir)
                .filter(|(slug, _)| slug == &configured)
                .map(|(_, root)| root),
            HostKind::RemoteSsh { .. } => None,
        };
        return Ok(Some((configured, local_root)));
    }

    match &target.host_kind {
        HostKind::Local => Ok(discover_git_repo_from_dir(&target.normalized_dir)
            .map(|(slug, root)| (slug, Some(root)))),
        HostKind::RemoteSsh { alias } => discover_remote_git_repo_from_dir(
            alias,
            target.remote_config.as_ref(),
            &target.normalized_dir,
        )
        .map(|opt_slug| opt_slug.map(|slug| (slug, None))),
    }
}

/// Cycles the Left Sidebar (`Expanded` / `Condensed`) and Right Drawer (open / collapsed sliver)
/// through the 4 canonical panel layout states (`Cmd+B`).
const fn cycle_panel_layout(
    sidebar_mode: SidebarMode,
    right_drawer_open: bool,
) -> (SidebarMode, bool) {
    match (sidebar_mode, right_drawer_open) {
        (SidebarMode::Expanded, true) => (SidebarMode::Expanded, false),
        (SidebarMode::Expanded, false) => (SidebarMode::Condensed, true),
        (SidebarMode::Condensed, true) => (SidebarMode::Condensed, false),
        (SidebarMode::Condensed, false) => (SidebarMode::Expanded, true),
    }
}

/// Active plain `Cmd+<key>` shortcuts (without Ctrl, Option, or Shift) handled by `CockpitShell`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlainCommandShortcut {
    /// Spawns a new local Session (`Cmd+N`).
    NewSession,
    /// Toggles the multi-Host System Monitor modal (`Cmd+S`).
    ToggleSystemMonitor,
    /// Closes the currently focused Session (`Cmd+W`).
    CloseSession,
    /// Cycles Left Sidebar and Right Drawer across all 4 panel layout states (`Cmd+B`).
    CyclePanelLayout,
    /// Toggles the 4-column Tickets Kanban Board modal (`Cmd+M`).
    ToggleTicketsKanban,
    /// Selects all visible terminal rows (`Cmd+A`).
    SelectAll,
    /// Copies the active terminal selection (`Cmd+C`).
    Copy,
    /// Cuts the active editable terminal prompt selection (`Cmd+X`); no-op on read-only output.
    Cut,
    /// Pastes clipboard text into the active terminal (`Cmd+V`).
    Paste,
}

/// Resolves plain `Cmd+<key>` cockpit shortcuts while leaving retired `Cmd+1..9` and unrelated chords unhandled.
fn resolve_plain_command_shortcut(
    key: &str,
    modifiers: KeyModifiers,
) -> Option<PlainCommandShortcut> {
    if !modifiers.platform || modifiers.control || modifiers.alt || modifiers.shift {
        return None;
    }
    match key {
        "n" => Some(PlainCommandShortcut::NewSession),
        "s" | "S" => Some(PlainCommandShortcut::ToggleSystemMonitor),
        "w" => Some(PlainCommandShortcut::CloseSession),
        "b" | "B" => Some(PlainCommandShortcut::CyclePanelLayout),
        "m" | "M" => Some(PlainCommandShortcut::ToggleTicketsKanban),
        "a" => Some(PlainCommandShortcut::SelectAll),
        "c" => Some(PlainCommandShortcut::Copy),
        "x" => Some(PlainCommandShortcut::Cut),
        "v" => Some(PlainCommandShortcut::Paste),
        _ => None,
    }
}

/// Returns `true` when `key` + `modifiers` matches `Cmd+Shift+S` (without Ctrl or Option) to toggle the Session Tracker & History modal.
fn is_toggle_session_tracker_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform
        && modifiers.shift
        && !modifiers.control
        && !modifiers.alt
        && key.eq_ignore_ascii_case("s")
}

/// Keyboard routing outcome while the multi-Host System Monitor modal is open (`RULE-024`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SystemMonitorKeyAction {
    /// Allow plain `Cmd+Q` to propagate to GPUI app quit.
    PassThroughQuit,
    /// Close the System Monitor modal (`Esc` or `Cmd+S`).
    Close,
    /// Trigger a full live refresh (`Cmd+R` / `Cmd+Shift+R`) while keeping the modal open.
    RefreshAll,
    /// Advance to the next Host tab (`Right` or `Tab`).
    NextHost,
    /// Move to the previous Host tab (`Left` or `Shift+Tab`).
    PrevHost,
    /// Swallow all other keys so nothing leaks to the terminal behind the modal.
    Consume,
}

/// Resolves keyboard capture while the System Monitor modal is open (`Esc`/`Cmd+S` close, `Tab`/`←→` switch Host, `Cmd+Q` pass-through).
fn resolve_system_monitor_key_action(key: &str, modifiers: KeyModifiers) -> SystemMonitorKeyAction {
    if should_pass_through_kanban_platform_key(key, modifiers) {
        return SystemMonitorKeyAction::PassThroughQuit;
    }
    let is_plain_escape = !modifiers.platform
        && !modifiers.control
        && !modifiers.alt
        && !modifiers.shift
        && key == "escape";
    if is_plain_escape
        || resolve_plain_command_shortcut(key, modifiers)
            == Some(PlainCommandShortcut::ToggleSystemMonitor)
    {
        return SystemMonitorKeyAction::Close;
    }
    if is_refresh_all_shortcut(key, modifiers) {
        return SystemMonitorKeyAction::RefreshAll;
    }
    if !modifiers.platform && !modifiers.control && !modifiers.alt {
        match key {
            "right" => return SystemMonitorKeyAction::NextHost,
            "left" => return SystemMonitorKeyAction::PrevHost,
            "tab" => {
                return if modifiers.shift {
                    SystemMonitorKeyAction::PrevHost
                } else {
                    SystemMonitorKeyAction::NextHost
                };
            }
            _ => {}
        }
    }
    SystemMonitorKeyAction::Consume
}

/// Computes bottom-right toast clearance above the terminal-scoped status bar when no open Right Drawer covers the bottom-right corner.
const fn resolve_toast_bottom_inset_px(status_bar_visible: bool, right_drawer_open: bool) -> f32 {
    if status_bar_visible && !right_drawer_open {
        STATUS_BAR_HEIGHT_PX
    } else {
        0.0
    }
}

/// Monotonic millisecond timestamp pinned in `sim_mode` so `⌘B` breathing outline renders at peak brightness (`1_200 ms`, half of `CMD_B_BREATH_PERIOD_MS`).
const SIM_BREATHING_NOW_MS: u64 = crate::theme::CMD_B_BREATH_PERIOD_MS / 2;

/// Returns the next 20 Hz sidebar breathing deadline strictly while the Context Drawer is hidden or at least one Session needs attention (`0 Hz` otherwise, `RULE-024`).
const fn sidebar_breathing_next_deadline_ms(
    now_ms: u64,
    right_drawer_hidden: bool,
    any_session_needs_attention: bool,
) -> Option<u64> {
    if right_drawer_hidden || any_session_needs_attention {
        Some(now_ms.saturating_add(crate::theme::BREATHING_FRAME_INTERVAL_MS))
    } else {
        None
    }
}

/// Returns `true` strictly for unmodified `Backspace` or unmodified `Delete` so normal typing after `Cmd+C` never deletes selections.
fn is_selection_delete_key(input: &TerminalKeyInput) -> bool {
    !input.modifiers.platform
        && !input.modifiers.control
        && !input.modifiers.alt
        && !input.modifiers.shift
        && matches!(input.key.as_str(), "backspace" | "delete")
}

/// Returns `true` when a `Cmd`-modified keystroke should pass through to global macOS GPUI bindings while the Kanban modal is open (plain `Cmd+Q`).
fn should_pass_through_kanban_platform_key(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform
        && !modifiers.control
        && !modifiers.alt
        && !modifiers.shift
        && key.eq_ignore_ascii_case("q")
}

/// Pure-Rust state for the centered confirmation dialog shown before closing a Session interactively.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CloseSessionConfirmModal {
    /// Target Session queued for close upon user confirmation.
    session_id: SessionId,
    /// Snapshot of the target Session title displayed in the confirmation prompt.
    session_title: String,
    /// Snapshot of the target Session's Host identifier displayed in parentheses.
    host_id: String,
}

impl CloseSessionConfirmModal {
    /// Constructs a new confirmation modal state for `session_id`, `session_title`, and `host_id`.
    fn new(
        session_id: SessionId,
        session_title: impl Into<String>,
        host_id: impl Into<String>,
    ) -> Self {
        Self {
            session_id,
            session_title: session_title.into(),
            host_id: host_id.into(),
        }
    }

    /// Formats the modal headline (`Close Session "<title>" (<host>)?`).
    fn prompt_title(&self) -> String {
        format!(
            r#"Close Session "{}" ({})?"#,
            self.session_title, self.host_id
        )
    }
}

/// Outcome of an interactive UI close request (`×` button, `⌘W`, or Sidebar context menu `Close`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum InteractiveCloseDecision {
    /// Open the centered confirmation modal for the target Session.
    Prompt(CloseSessionConfirmModal),
    /// Close the target Session immediately without prompting.
    CloseImmediately(SessionId),
    /// Target Session no longer exists; ignore cleanly.
    IgnoreMissing,
}

/// Decides whether an interactive close request opens a confirmation dialog or closes immediately (`RULE-027`).
fn resolve_interactive_close_decision(
    confirm_close_session: bool,
    session_id: SessionId,
    session_info: Option<(&str, &str)>,
) -> InteractiveCloseDecision {
    let Some((title, host_id)) = session_info else {
        return InteractiveCloseDecision::IgnoreMissing;
    };
    if confirm_close_session {
        InteractiveCloseDecision::Prompt(CloseSessionConfirmModal::new(session_id, title, host_id))
    } else {
        InteractiveCloseDecision::CloseImmediately(session_id)
    }
}

/// Keyboard routing outcome while the Session close confirmation modal owns focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseSessionConfirmKeyAction {
    /// Confirm and close the target Session (plain `Enter`).
    Confirm,
    /// Dismiss the confirmation modal without closing (plain `Esc`).
    Cancel,
    /// Absorb the keystroke so nothing leaks to the terminal or background shortcuts.
    Consume,
    /// Allow global macOS app quit (`Cmd+Q`) to pass through.
    PassThrough,
}

/// Resolves keyboard input while the Session close confirmation modal is open (`RULE-027`).
fn resolve_close_session_confirm_key(
    key: &str,
    modifiers: KeyModifiers,
) -> CloseSessionConfirmKeyAction {
    if should_pass_through_kanban_platform_key(key, modifiers) {
        return CloseSessionConfirmKeyAction::PassThrough;
    }
    let unmodified =
        !modifiers.platform && !modifiers.control && !modifiers.alt && !modifiers.shift;
    if unmodified {
        match key {
            "escape" => return CloseSessionConfirmKeyAction::Cancel,
            "enter" => return CloseSessionConfirmKeyAction::Confirm,
            _ => {}
        }
    }
    CloseSessionConfirmKeyAction::Consume
}

/// Clears `pending` if it targets `closed_session_id`, returning `true` when a modal was dismissed.
fn clear_close_confirm_for_session(
    pending: &mut Option<CloseSessionConfirmModal>,
    closed_session_id: SessionId,
) -> bool {
    if pending
        .as_ref()
        .is_some_and(|modal| modal.session_id == closed_session_id)
    {
        *pending = None;
        true
    } else {
        false
    }
}

/// Renders the centered Session close confirmation modal card above a click-to-cancel backdrop.
fn render_close_session_confirm_modal(
    modal: &CloseSessionConfirmModal,
    viewport_width_px: f32,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let card_width_px = (viewport_width_px - 2.0 * CLOSE_CONFIRM_EDGE_MARGIN_PX)
        .clamp(CLOSE_CONFIRM_MIN_WIDTH_PX, CLOSE_CONFIRM_MAX_WIDTH_PX);
    let modal_card = div()
        .id("close-session-confirm-card")
        .w(px(card_width_px))
        .max_w_full()
        .rounded_lg()
        .bg(rgb(colors.bg_panel))
        .border_1()
        .border_color(rgb(colors.border_subtle))
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child(modal.prompt_title()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child("This ends the Session process and removes it from the Sidebar."),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .pt_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child("Esc to cancel · Enter to close"),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .id("close-session-confirm-cancel")
                                .flex_shrink_0()
                                .px_3()
                                .py_1p5()
                                .rounded_md()
                                .cursor_pointer()
                                .bg(rgb(colors.bg_surface))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text_secondary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, window, cx| {
                                        cx.stop_propagation();
                                        shell.cancel_close_session_confirm(window, cx);
                                    }),
                                )
                                .child("Cancel"),
                        )
                        .child(
                            div()
                                .id("close-session-confirm-submit")
                                .flex_shrink_0()
                                .px_3()
                                .py_1p5()
                                .rounded_md()
                                .cursor_pointer()
                                .bg(rgb(colors.bg_window))
                                .border_1()
                                .border_color(rgb(colors.status_error))
                                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.status_error))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, window, cx| {
                                        cx.stop_propagation();
                                        shell.confirm_close_session_modal(window, cx);
                                    }),
                                )
                                .child("Close Session"),
                        ),
                ),
        );

    div()
        .id("close-session-confirm-backdrop")
        .occlude()
        .absolute()
        .inset_0()
        .bg(rgba(CLOSE_CONFIRM_BACKDROP_RGBA))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.cancel_close_session_confirm(window, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.cancel_close_session_confirm(window, cx);
            }),
        )
        .child(modal_card)
}

/// Returns `true` when `key` + `modifiers` matches `Cmd+M` (primary) or `Cmd+Shift+K` (alias) without Ctrl or Option to toggle the Tickets Kanban board.
fn is_toggle_tickets_kanban_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    if !modifiers.platform || modifiers.control || modifiers.alt {
        return false;
    }
    (!modifiers.shift && key.eq_ignore_ascii_case("m"))
        || (modifiers.shift && key.eq_ignore_ascii_case("k"))
}

/// Precedence outcome when pressing `Escape` while Tickets modal overlays (Detail and/or Kanban) are open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TicketsModalEscapeAction {
    /// Dismiss the floating runbook step-progress popover without closing underlying Ticket modals.
    CloseRunbookPopover,
    /// Close the topmost Ticket Detail zoom modal without dismissing the Kanban board behind it.
    CloseDetail,
    /// Cancel the inline Dispatch launcher while keeping the Kanban board open.
    CancelDispatchLauncher,
    /// Zoom the Kanban board closed.
    CloseBoard,
    /// No-op when every open Tickets modal is already closing or closed.
    Ignore,
}

/// Resolves `Escape` precedence across stacked Tickets modals: Runbook popover first, Detail second, Dispatch launcher third, Kanban board fourth.
const fn resolve_tickets_modal_escape_action(
    has_runbook_popover: bool,
    detail_interactive: bool,
    has_dispatch_launcher: bool,
    kanban_interactive: bool,
) -> TicketsModalEscapeAction {
    if has_runbook_popover {
        TicketsModalEscapeAction::CloseRunbookPopover
    } else if detail_interactive {
        TicketsModalEscapeAction::CloseDetail
    } else if !kanban_interactive {
        TicketsModalEscapeAction::Ignore
    } else if has_dispatch_launcher {
        TicketsModalEscapeAction::CancelDispatchLauncher
    } else {
        TicketsModalEscapeAction::CloseBoard
    }
}

/// Terminal font-size zoom actions matched from macOS `Cmd` keyboard shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalZoomShortcut {
    /// Increase terminal font size (`Cmd+=`, `Cmd++`, `Cmd+Shift+=`, `Cmd+NumpadAdd`).
    ZoomIn,
    /// Decrease terminal font size (`Cmd-`, `Cmd+NumpadSubtract`).
    ZoomOut,
    /// Reset terminal font size to default `13 px` (`Cmd+0`, without `Shift`).
    Reset,
}

/// Resolves macOS terminal font-size zoom shortcuts (`Cmd+`/`Cmd=`, `Cmd-`, `Cmd+0`), leaving `Cmd+Shift+0`
/// free for `ResetLayout` and rejecting `Ctrl`/`Alt` combinations.
fn resolve_terminal_zoom_shortcut(
    key: &str,
    modifiers: KeyModifiers,
) -> Option<TerminalZoomShortcut> {
    if !modifiers.platform || modifiers.control || modifiers.alt {
        return None;
    }
    match key.trim().to_ascii_lowercase().as_str() {
        "+" | "=" | "equal" | "plus" | "numpadadd" | "kp_add" => Some(TerminalZoomShortcut::ZoomIn),
        "-" | "minus" | "numpadsubtract" | "kp_subtract" if !modifiers.shift => {
            Some(TerminalZoomShortcut::ZoomOut)
        }
        "0" | "numpad0" | "kp_0" if !modifiers.shift => Some(TerminalZoomShortcut::Reset),
        _ => None,
    }
}

/// Returns `true` when `key` + `modifiers` matches `Cmd+R` or `Cmd+Shift+R` anywhere without `Ctrl` or `Alt`.
fn is_refresh_all_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform && !modifiers.control && !modifiers.alt && key.eq_ignore_ascii_case("r")
}

/// Keeps legacy top-level `terminal_font_size_px` and nested `terminal.font_size_px` synchronized on startup.
fn sync_app_settings_terminal_font_size(settings: &mut AppSettings) {
    let legacy = clamp_terminal_font_size_px(settings.terminal_font_size_px);
    let nested = clamp_terminal_font_size_px(settings.terminal.font_size_px);
    let resolved = if nested != DEFAULT_TERMINAL_FONT_SIZE_PX {
        nested
    } else {
        legacy
    };
    settings.terminal_font_size_px = resolved;
    settings.terminal.font_size_px = resolved;
}

/// Pure gating helper ensuring cursor blinking arms a timer ONLY when active, focused, visible, and enabled (strictly 0 Hz idle otherwise).
const fn should_blink_terminal_cursor(
    window_is_active: bool,
    terminal_is_focused: bool,
    cursor: Option<TerminalCursor>,
    setting_override: Option<bool>,
) -> bool {
    if !window_is_active || !terminal_is_focused {
        return false;
    }
    let Some(cursor) = cursor else {
        return false;
    };
    if !cursor.visible {
        return false;
    }
    match setting_override {
        Some(flag) => flag,
        None => cursor.blinking,
    }
}

/// Computes the exact earliest next wakeup deadline across Buddy animation frames, ambient bar frames, runtime silence/telemetry timers,
/// debounced session saves, active Keep Alive probes, Tickets status/auto-refresh deadlines, active toast auto-dismiss deadlines, and the 0.5 Hz idle `UiHeartbeat` ceiling.
#[allow(clippy::too_many_arguments)]
fn compute_next_shell_deadline_ms(
    now_ms: u64,
    buddy_deadline_ms: Option<u64>,
    ambient_deadline_ms: Option<u64>,
    runtime_deadline_ms: Option<u64>,
    sessions_flush_deadline_ms: Option<u64>,
    power_probe_deadline_ms: Option<u64>,
    tickets_deadline_ms: Option<u64>,
    toast_deadline_ms: Option<u64>,
) -> u64 {
    let mut deadline = now_ms.saturating_add(UI_HEARTBEAT_IDLE_INTERVAL_MS);
    for candidate in [
        buddy_deadline_ms,
        ambient_deadline_ms,
        runtime_deadline_ms,
        sessions_flush_deadline_ms,
        power_probe_deadline_ms,
        tickets_deadline_ms,
        toast_deadline_ms,
    ]
    .into_iter()
    .flatten()
    {
        deadline = deadline.min(candidate);
    }
    deadline
}

/// Arms one `CVDisplayLink`-aligned `window.on_next_frame` callback so sustained PTY bursts coalesce cleanly to
/// native 120 Hz ProMotion (8.33 ms) without timer jitter and stop completely once output goes idle.
fn arm_next_frame_drain(
    window: &mut Window,
    entity: gpui::WeakEntity<CockpitShell>,
    pty_wakeup: WakeupSignal,
    expected_generation: u64,
) {
    window.on_next_frame(move |window, cx| {
        let next_generation = entity.update(cx, |shell, cx| {
            if shell.frame_drain_generation != expected_generation {
                return None;
            }
            shell.active_frame_drain = None;
            let wakeup_pending = pty_wakeup.take_pending();
            let has_pending = shell.pty_drain_pending_for_frame || wakeup_pending;
            shell.pty_drain_pending_for_frame = false;
            if !shell.window_is_active {
                if has_pending {
                    pty_wakeup.signal();
                }
                return None;
            }
            if has_pending {
                shell.ui_heartbeat.record_now();
                let drained_any = shell.drain_pty_events_and_side_effects(cx);
                if drained_any || shell.pty_drain_pending_for_frame || pty_wakeup.is_pending() {
                    let generation = shell.frame_drain_generation;
                    shell.active_frame_drain = Some((generation, Instant::now()));
                    return Some(generation);
                }
            }
            None
        });
        if let Ok(Some(generation)) = next_generation {
            arm_next_frame_drain(window, entity, pty_wakeup, generation);
        }
    });
}

/// Loads `[mcp]` config, resolves `control.sock`, and binds `UnixControlListener` forwarding requests into an `mpsc` channel.
/// Returns `(receiver, listener, startup_error)`; if another live instance already owns the socket, returns `(None, None, None)`.
fn start_control_socket_listener(
    options: &LaunchOptions,
    ui_heartbeat: Arc<UiHeartbeat>,
    pty_pids: PtyPidProvider,
    control_wakeup: WakeupSignal,
) -> (
    Option<mpsc::Receiver<PendingControlRequest>>,
    Option<UnixControlListener>,
    Option<String>,
) {
    // Check `[mcp]` configuration first; refuse to bind control.sock if config is invalid (`PROG-075`).
    let config = match McpConfig::load_default() {
        Ok(config) => config,
        Err(err) => return (None, None, Some(err.to_string())),
    };
    let socket_path = match config.resolve_socket_path(options.socket_path.as_deref()) {
        Ok(path) => path,
        Err(err) => return (None, None, Some(err.to_string())),
    };
    let policy = McpPolicy::with_orchestrate(options.allow_orchestrate || config.allow_orchestrate);
    let (tx, rx) = mpsc::channel::<PendingControlRequest>();

    match UnixControlListener::bind_with_heartbeat_and_pty_pids(
        socket_path,
        policy,
        ui_heartbeat,
        pty_pids,
        move |command| {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            let timed_out = Arc::new(AtomicBool::new(false));
            tx.send(PendingControlRequest {
                command,
                reply: reply_tx,
                timed_out: Arc::clone(&timed_out),
            })
            .map_err(|_| {
                ControlError::ExecutionFailed("OwO Mux UI loop is no longer running".into())
            })?;
            control_wakeup.signal();
            match reply_rx.recv_timeout(CONTROL_COMMAND_REPLY_TIMEOUT) {
                Ok(result) => result,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    timed_out.store(true, Ordering::SeqCst);
                    Err(ControlError::ExecutionFailed(
                        "timed out waiting for OwO Mux UI to handle control command".into(),
                    ))
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    timed_out.store(true, Ordering::SeqCst);
                    Err(ControlError::ExecutionFailed(
                        "OwO Mux UI loop closed before handling control command".into(),
                    ))
                }
            }
        },
    ) {
        Ok(listener) => (Some(rx), Some(listener), None),
        Err(ControlError::AlreadyListening { path }) => {
            eprintln!(
                "owo-mux control socket already owned by a live instance at {}; skipping bind",
                path.display()
            );
            (None, None, None)
        }
        Err(err) => (None, None, Some(err.to_string())),
    }
}

/// Loads persisted `AppSettings` on startup, degrading gracefully to defaults on missing or corrupt files (`PROG-074`).
fn restore_startup_settings(path: Option<&Path>) -> AppSettings {
    let Some(path) = path else {
        return AppSettings::default();
    };
    let (settings, err) = load_app_settings_or_default(path);
    if let Some(err) = err {
        eprintln!(
            "owo-mux failed to load persisted settings ({}): {err}; using defaults",
            path.display()
        );
    }
    settings
}

/// Loads persisted ambient sliver visibility and preset on startup, defaulting to hidden Aurora Drift.
fn restore_startup_ambient_state(path: Option<&Path>) -> AmbientSliverState {
    let Some(path) = path else {
        return AmbientSliverState::default();
    };
    match load_ambient_state(path) {
        Ok(Some(state)) => state,
        Ok(None) => AmbientSliverState::default(),
        Err(err) => {
            eprintln!(
                "owo-mux failed to load persisted ambient state ({}): {err}; using defaults",
                path.display()
            );
            AmbientSliverState::default()
        }
    }
}

/// Returns `true` when `key` and `modifiers` match the `Cmd+Shift+V` ambient sliver toggle shortcut.
fn resolve_ambient_toggle_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform
        && modifiers.shift
        && !modifiers.control
        && !modifiers.alt
        && key.eq_ignore_ascii_case("v")
}

/// Direction for stepping focus across Sessions via keyboard shortcuts (`Cmd+Up`/`Cmd+Down` or `Cmd+Option+Up`/`Cmd+Option+Down`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionSwitchDirection {
    /// Focus the previous Session in Sidebar order, wrapping from the first Session to the last.
    Previous,
    /// Focus the next Session in Sidebar order, wrapping from the last Session to the first.
    Next,
}

/// Resolves a keyboard shortcut to a `SessionSwitchDirection`, accepting `Cmd+Up`/`Cmd+Down`
/// and `Cmd+Option+Up`/`Cmd+Option+Down` while rejecting unrelated modifiers and keys.
fn resolve_session_switch_shortcut(
    key: &str,
    modifiers: KeyModifiers,
) -> Option<SessionSwitchDirection> {
    if !modifiers.platform || modifiers.control || modifiers.shift {
        return None;
    }
    match key {
        "up" => Some(SessionSwitchDirection::Previous),
        "down" => Some(SessionSwitchDirection::Next),
        _ => None,
    }
}

/// Returns `true` when `(key, modifiers)` matches the `Cmd+\` shortcut toggling the Left Sessions Sidebar.
fn is_toggle_sidebar_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform && !modifiers.control && !modifiers.alt && !modifiers.shift && key == "\\"
}

/// Returns `true` when `(key, modifiers)` matches the `Cmd+Shift+C` smart visible-screen copy shortcut.
fn is_copy_visible_screen_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform
        && modifiers.shift
        && !modifiers.control
        && !modifiers.alt
        && key.eq_ignore_ascii_case("c")
}

/// Returns `true` when `Cmd` alone is held (without `Ctrl`, `Alt`, or `Shift`) for terminal link hover and open.
const fn is_cmd_link_modifier_active(modifiers: KeyModifiers) -> bool {
    modifiers.platform && !modifiers.control && !modifiers.alt && !modifiers.shift
}

/// Returns `true` when a left mouse-down event is a plain `Cmd+Click` gesture for opening URLs.
const fn is_cmd_click_open_url_gesture(click_count: usize, modifiers: KeyModifiers) -> bool {
    click_count >= 1 && is_cmd_link_modifier_active(modifiers)
}

/// Enables default lid-safe Keep Alive on startup, returning any OS assertion error message without crashing (`RULE-025`).
fn enable_startup_keep_alive<P: PowerAssertion>(
    keep_alive: &mut KeepAliveController<P>,
) -> Option<String> {
    match keep_alive.enable() {
        Ok(_) => None,
        Err(err) => Some(err.to_string()),
    }
}

/// Maps a named `LayoutPreset` to the target 2-state `SidebarMode` (`Focus` condenses to `60 px`; `Default` and `Review` expand to `264 px`).
const fn sidebar_mode_for_layout_preset(preset: LayoutPreset) -> SidebarMode {
    match preset {
        LayoutPreset::Focus => SidebarMode::Condensed,
        LayoutPreset::Default | LayoutPreset::Review => SidebarMode::Expanded,
    }
}

/// Applies `next_mode` to `runtime` and updates `sidebar_mode` atomically (`PROG-064`, `RULE-027`).
///
/// Ensures `PanelSlot::Sidebar` stays visible before mutating `sidebar_mode`. Returns `Ok(true)` when `sidebar_mode` changed.
fn apply_sidebar_mode_transition<S: SessionBackend, T: TerminalBackend>(
    runtime: &mut CockpitRuntime<S, T>,
    sidebar_mode: &mut SidebarMode,
    next_mode: SidebarMode,
) -> Result<bool, CoreError> {
    let previous = *sidebar_mode;
    if !runtime.controller().is_panel_visible(PanelSlot::Sidebar) {
        runtime.set_panel_visible(PanelSlot::Sidebar, true)?;
    }
    *sidebar_mode = next_mode;
    Ok(previous != next_mode)
}

/// Resets runtime panel visibility to `LayoutPreset::Default` and expands `sidebar_mode` (`RULE-027`).
fn apply_default_layout_reset<S: SessionBackend, T: TerminalBackend>(
    runtime: &mut CockpitRuntime<S, T>,
    sidebar_mode: &mut SidebarMode,
) -> Result<JsonValue, ControlError> {
    let layout =
        apply_layout_to_runtime(runtime, Some(LayoutPreset::Default), None, None, None, None)?;
    apply_sidebar_mode_transition(runtime, sidebar_mode, SidebarMode::Expanded)?;
    Ok(layout)
}

/// Dismisses incompatible Sidebar overlays after a `SidebarMode` transition (`RULE-027`):
/// always clears `sidebar_context_menu` (anchored to stale pixel coordinates) and closes `sidebar_rename`
/// outside `Expanded`.
fn dismiss_sidebar_overlays_for_mode(
    mode: SidebarMode,
    sidebar_rename: &mut Option<InlineSidebarRename>,
    sidebar_context_menu: &mut Option<(SidebarContextMenuTarget, Point<Pixels>)>,
) {
    *sidebar_context_menu = None;
    match mode {
        SidebarMode::Condensed => {
            *sidebar_rename = None;
        }
        SidebarMode::Expanded => {}
    }
}

/// Keyboard routing outcome while the floating Buddy character picker is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuddyPickerKeyOutcome {
    /// Unmodified `Escape` dismissed the picker and consumed the keystroke.
    Dismissed,
    /// A non-`Cmd` keystroke was swallowed so obscured terminal PTYs never receive stray typing.
    Consumed,
    /// No picker was open or a `Cmd` shortcut was pressed; continue normal shell shortcut routing.
    PassThrough,
}

/// Routes keyboard input while a floating picker popover (`buddy_picker`, `#ambient-style-popover`, or `runbook_popover`) is open:
/// dismisses on unmodified `Escape`, lets `Cmd` shortcuts pass through, and consumes other keys so they never leak to a PTY (`RULE-027`).
fn route_floating_picker_key(
    is_open: bool,
    key: &str,
    modifiers: KeyModifiers,
) -> BuddyPickerKeyOutcome {
    if !is_open || modifiers.platform {
        return BuddyPickerKeyOutcome::PassThrough;
    }
    if !modifiers.control && !modifiers.alt && !modifiers.shift && key == "escape" {
        BuddyPickerKeyOutcome::Dismissed
    } else {
        BuddyPickerKeyOutcome::Consumed
    }
}

/// Handles keyboard input while `buddy_picker` is open: dismisses on unmodified `Escape`,
/// lets `Cmd` shortcuts pass through, and consumes other keystrokes so they never leak to a PTY.
fn handle_buddy_picker_key(
    buddy_picker: &mut Option<BuddyCharacterPickerState>,
    key: &str,
    modifiers: KeyModifiers,
) -> BuddyPickerKeyOutcome {
    let outcome = route_floating_picker_key(buddy_picker.is_some(), key, modifiers);
    if outcome == BuddyPickerKeyOutcome::Dismissed {
        *buddy_picker = None;
    }
    outcome
}

/// Cancels an armed or active Sidebar Session or Folder drag on unmodified `Escape`, returning `true` when consumed.
fn handle_sidebar_drag_escape_key(
    sidebar_drag: &mut Option<SessionDragReorderState>,
    key: &str,
    modifiers: KeyModifiers,
) -> bool {
    if sidebar_drag.is_some()
        && !modifiers.platform
        && !modifiers.control
        && !modifiers.alt
        && !modifiers.shift
        && key == "escape"
    {
        *sidebar_drag = None;
        true
    } else {
        false
    }
}

/// Maximum number of secondary configured/installed `[agents.*]` profiles listed in the right-click Sessions panel menu (`PROG-051`).
const MAX_CONTEXT_MENU_EXTRA_AGENTS: usize = 6;

/// Action executed when the user clicks an item in the floating Left Sessions Sidebar context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SidebarContextMenuAction {
    /// Spawns a new interactive login shell Session on the active/default Host.
    CreateSession,
    /// Spawns a new coding agent Session from `[agents.<profile_id>]`, optionally placed directly into `folder_id`.
    CreateAgent {
        /// Canonical `[agents.<id>]` profile identifier to launch.
        profile_id: String,
        /// Optional destination folder identifier (`None` spawns at root).
        folder_id: Option<String>,
    },
    /// Creates a new empty Sidebar folder and opens inline rename on it.
    CreateFolder,
    /// Spawns a new Session directly inside the specified folder.
    CreateSessionInFolder(String),
    /// Opens inline rename on the specified folder.
    RenameFolder(String),
    /// Toggles collapsed state of the specified folder.
    ToggleFolderCollapsed(String),
    /// Deletes the folder and moves all its Sessions back to root without closing them.
    UngroupFolder(String),
    /// Opens inline rename on the specified Session.
    RenameSession(SessionId),
    /// Opens the floating Buddy character picker for the specified Session.
    ChangeCharacter(SessionId),
    /// Creates a new folder containing the specified Session and opens inline rename on it.
    CreateFolderWithSession(SessionId),
    /// Moves the specified Session into a target folder (`Some`) or back to root (`None`).
    MoveSessionToFolder(SessionId, Option<String>),
    /// Closes the specified Session (honoring `confirm_close_session`).
    CloseSession(SessionId),
}

/// Pure view-model entry rendered inside the floating Left Sessions Sidebar context menu (`RULE-024`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum SidebarContextMenuEntry {
    /// Horizontal separator between menu action groups.
    Divider,
    /// Clickable menu row bound to a typed `SidebarContextMenuAction`.
    Action {
        /// Stable GPUI element id prefix for this menu item.
        id: &'static str,
        /// Human-readable menu item label.
        label: String,
        /// Renders label in `status_error` red for destructive actions like `Close Session`.
        destructive: bool,
        /// Action executed on left click.
        action: SidebarContextMenuAction,
    },
}

/// Collects additional configured custom or installed built-in `[agents.*]` profiles (excluding `default_agent_id` and `zsh`)
/// for the right-click Sessions panel menu, bounded by `MAX_CONTEXT_MENU_EXTRA_AGENTS` (`RULE-024`).
fn collect_secondary_context_menu_agents(
    agents: &AgentRegistry,
    default_agent_id: &str,
    installed_agents: &HashSet<String>,
) -> Vec<String> {
    let mut extra = Vec::new();
    for profile in agents.profiles() {
        if profile.id.eq_ignore_ascii_case(default_agent_id)
            || profile.id.eq_ignore_ascii_case(DEFAULT_AGENT_FALLBACK)
        {
            continue;
        }
        let is_installed = installed_agents
            .iter()
            .any(|installed| installed.eq_ignore_ascii_case(&profile.id));
        if agents.is_custom(&profile.id) || is_installed {
            extra.push(profile.id.clone());
            if extra.len() >= MAX_CONTEXT_MENU_EXTRA_AGENTS {
                break;
            }
        }
    }
    extra
}

/// Projects the menu items for a right-click on Sidebar empty space, a Folder header, or a Session row (`RULE-024`).
fn build_sidebar_context_menu_entries(
    target: &SidebarContextMenuTarget,
    controller: &CockpitController,
    agents: &AgentRegistry,
    default_agent_id: &str,
    installed_agents: &HashSet<String>,
) -> Vec<SidebarContextMenuEntry> {
    let resolved_default_agent = agents
        .resolve_profile(default_agent_id)
        .map_or(DEFAULT_AGENT_FALLBACK, |profile| profile.id.as_str());
    match target {
        SidebarContextMenuTarget::PanelBackground => {
            let mut entries = vec![
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-new-folder",
                    label: "New Folder".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::CreateFolder,
                },
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-new-agent",
                    label: format!("New Agent ({resolved_default_agent})"),
                    destructive: false,
                    action: SidebarContextMenuAction::CreateAgent {
                        profile_id: resolved_default_agent.to_string(),
                        folder_id: None,
                    },
                },
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-create-session",
                    label: "New Session (Shell)".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::CreateSession,
                },
            ];
            let extra_agents = collect_secondary_context_menu_agents(
                agents,
                resolved_default_agent,
                installed_agents,
            );
            if !extra_agents.is_empty() {
                entries.push(SidebarContextMenuEntry::Divider);
                for profile_id in extra_agents {
                    entries.push(SidebarContextMenuEntry::Action {
                        id: "sidebar-context-new-agent-profile",
                        label: format!("New Agent: {profile_id}"),
                        destructive: false,
                        action: SidebarContextMenuAction::CreateAgent {
                            profile_id,
                            folder_id: None,
                        },
                    });
                }
            }
            entries
        }
        SidebarContextMenuTarget::Folder(folder_id) => {
            let Some(folder) = controller.folder(folder_id) else {
                return Vec::new();
            };
            let toggle_label = if folder.collapsed {
                "Expand Folder"
            } else {
                "Collapse Folder"
            };
            vec![
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-new-agent-in-folder",
                    label: format!("New Agent in Folder ({resolved_default_agent})"),
                    destructive: false,
                    action: SidebarContextMenuAction::CreateAgent {
                        profile_id: resolved_default_agent.to_string(),
                        folder_id: Some(folder.id.clone()),
                    },
                },
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-create-session-in-folder",
                    label: "New Session in Folder".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::CreateSessionInFolder(folder.id.clone()),
                },
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-rename-folder",
                    label: "Rename Folder".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::RenameFolder(folder.id.clone()),
                },
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-toggle-folder",
                    label: toggle_label.into(),
                    destructive: false,
                    action: SidebarContextMenuAction::ToggleFolderCollapsed(folder.id.clone()),
                },
                SidebarContextMenuEntry::Divider,
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-ungroup-folder",
                    label: "Delete Folder (Keep Sessions)".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::UngroupFolder(folder.id.clone()),
                },
            ]
        }
        SidebarContextMenuTarget::Session(session_id) => {
            let Some(session) = controller.session(*session_id) else {
                return Vec::new();
            };
            let current_folder_id = session.folder_id.as_deref();
            let mut entries = vec![
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-rename",
                    label: "Rename".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::RenameSession(*session_id),
                },
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-change-character",
                    label: "Change Character…".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::ChangeCharacter(*session_id),
                },
                SidebarContextMenuEntry::Divider,
                SidebarContextMenuEntry::Action {
                    id: "sidebar-context-new-folder-with-session",
                    label: "New Folder with Session".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::CreateFolderWithSession(*session_id),
                },
            ];

            for folder in controller.folders() {
                if current_folder_id != Some(folder.id.as_str()) {
                    entries.push(SidebarContextMenuEntry::Action {
                        id: "sidebar-context-move-to-folder",
                        label: format!("Move to {}", folder.name),
                        destructive: false,
                        action: SidebarContextMenuAction::MoveSessionToFolder(
                            *session_id,
                            Some(folder.id.clone()),
                        ),
                    });
                }
            }
            if current_folder_id.is_some() {
                entries.push(SidebarContextMenuEntry::Action {
                    id: "sidebar-context-remove-from-folder",
                    label: "Remove from Folder".into(),
                    destructive: false,
                    action: SidebarContextMenuAction::MoveSessionToFolder(*session_id, None),
                });
            }
            entries.push(SidebarContextMenuEntry::Divider);
            entries.push(SidebarContextMenuEntry::Action {
                id: "sidebar-context-new-agent",
                label: format!("New Agent ({resolved_default_agent})"),
                destructive: false,
                action: SidebarContextMenuAction::CreateAgent {
                    profile_id: resolved_default_agent.to_string(),
                    folder_id: None,
                },
            });
            entries.push(SidebarContextMenuEntry::Action {
                id: "sidebar-context-create-session",
                label: "New Session (Shell)".into(),
                destructive: false,
                action: SidebarContextMenuAction::CreateSession,
            });
            entries.push(SidebarContextMenuEntry::Divider);
            entries.push(SidebarContextMenuEntry::Action {
                id: "sidebar-context-close",
                label: "Close Session".into(),
                destructive: true,
                action: SidebarContextMenuAction::CloseSession(*session_id),
            });
            entries
        }
    }
}

/// Estimates the floating Sidebar context menu height in logical pixels for viewport clamping (`RULE-027`).
fn estimate_sidebar_context_menu_height(entries: &[SidebarContextMenuEntry]) -> f32 {
    let mut item_count = 0usize;
    let mut divider_count = 0usize;
    for entry in entries {
        match entry {
            SidebarContextMenuEntry::Divider => divider_count = divider_count.saturating_add(1),
            SidebarContextMenuEntry::Action { .. } => item_count = item_count.saturating_add(1),
        }
    }
    estimate_terminal_context_menu_height(item_count, divider_count)
}

/// Returns `true` when `drag` still references a live, draggable Session or Folder in `controller` (`RULE-027`).
fn is_sidebar_drag_valid(controller: &CockpitController, drag: &SessionDragReorderState) -> bool {
    match &drag.source {
        SidebarDragSource::Session(session_id) => {
            (controller.sessions().len() > 1 || !controller.folders().is_empty())
                && controller.session(*session_id).is_some()
        }
        SidebarDragSource::Folder(folder_id) => {
            controller.folders().len() > 1 && controller.folder(folder_id).is_some()
        }
    }
}

/// Outcome returned by `commit_sidebar_drag_drop` when finalizing a Left Sessions Sidebar drag.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SidebarDragCommitOutcome {
    /// Drag was sub-threshold (Session), canceled, or landed on a no-op slot with unchanged folder membership.
    NoOp,
    /// Reordered a Session or Folder, and/or moved a Session into or out of a folder.
    Moved,
    /// Grouped two root Sessions into a newly created folder (`folder_id`) so the shell can open inline rename on it.
    CreatedFolder(String),
    /// Folder press released below `SESSION_DRAG_THRESHOLD_PX`, so the shell should toggle `folder_id` collapsed/expanded.
    ToggleFolder(String),
}

/// Completes a Sidebar Session or Folder drag on mouse-up: clears `sidebar_drag`, applies `InsertBefore`,
/// `GroupWithSession`, `IntoFolder`, `InsertFolderBefore`, or sub-threshold `ToggleFolder`, and switches
/// Session persistence tracking to manual order on Session changes.
fn commit_sidebar_drag_drop<S: SessionBackend, T: TerminalBackend>(
    sidebar_drag: &mut Option<SessionDragReorderState>,
    runtime: &mut CockpitRuntime<S, T>,
    live_saved_session_slots: &mut HashMap<SessionId, usize>,
    user_reordered_sessions: &mut bool,
) -> Result<SidebarDragCommitOutcome, CoreError> {
    let Some(drag) = sidebar_drag.take() else {
        return Ok(SidebarDragCommitOutcome::NoOp);
    };

    match drag.source.clone() {
        SidebarDragSource::Folder(dragged_folder_id) => {
            let folders = runtime.controller().folders();
            let folder_count = folders.len();
            let Some(current_source_index) = folders
                .iter()
                .position(|folder| folder.id == dragged_folder_id)
            else {
                return Ok(SidebarDragCommitOutcome::NoOp);
            };
            if !drag.is_dragging {
                return Ok(SidebarDragCommitOutcome::ToggleFolder(dragged_folder_id));
            }
            let Some(SidebarDropTarget::InsertFolderBefore {
                folder_slot_index, ..
            }) = drag.active_drop_target()
            else {
                return Ok(SidebarDragCommitOutcome::NoOp);
            };
            let Some(target_index) =
                drop_slot_to_target_index(current_source_index, *folder_slot_index, folder_count)
            else {
                return Ok(SidebarDragCommitOutcome::NoOp);
            };
            if runtime.reorder_folder(&dragged_folder_id, target_index)? {
                Ok(SidebarDragCommitOutcome::Moved)
            } else {
                Ok(SidebarDragCommitOutcome::NoOp)
            }
        }
        SidebarDragSource::Session(dragged_session_id) => {
            let Some(drop_target) = drag.active_drop_target().cloned() else {
                return Ok(SidebarDragCommitOutcome::NoOp);
            };
            let sessions = runtime.controller().sessions();
            let session_count = sessions.len();
            let Some(current_source_index) = sessions
                .iter()
                .position(|session| session.id == dragged_session_id)
            else {
                return Ok(SidebarDragCommitOutcome::NoOp);
            };

            match drop_target {
                SidebarDropTarget::GroupWithSession(target_session_id) => {
                    if runtime.controller().session(target_session_id).is_none()
                        || target_session_id == dragged_session_id
                    {
                        return Ok(SidebarDragCommitOutcome::NoOp);
                    }
                    let folder = runtime.group_sessions_into_folder(
                        dragged_session_id,
                        target_session_id,
                        DEFAULT_NEW_FOLDER_NAME,
                    )?;
                    *user_reordered_sessions = true;
                    live_saved_session_slots.clear();
                    Ok(SidebarDragCommitOutcome::CreatedFolder(folder.id))
                }
                SidebarDropTarget::IntoFolder(folder_id) => {
                    if runtime.controller().folder(&folder_id).is_none() {
                        return Ok(SidebarDragCommitOutcome::NoOp);
                    }
                    let folder_changed =
                        runtime.set_session_folder(dragged_session_id, Some(&folder_id))?;
                    let expanded_changed = runtime.set_folder_collapsed(&folder_id, false)?;
                    if folder_changed || expanded_changed {
                        *user_reordered_sessions = true;
                        live_saved_session_slots.clear();
                        Ok(SidebarDragCommitOutcome::Moved)
                    } else {
                        Ok(SidebarDragCommitOutcome::NoOp)
                    }
                }
                SidebarDropTarget::InsertBefore {
                    session_slot_index,
                    target_folder_id,
                    ..
                } => {
                    let valid_target_folder = target_folder_id
                        .as_deref()
                        .filter(|folder_id| runtime.controller().folder(folder_id).is_some());
                    let folder_changed =
                        runtime.set_session_folder(dragged_session_id, valid_target_folder)?;
                    let order_changed = if let Some(target_index) = drop_slot_to_target_index(
                        current_source_index,
                        session_slot_index,
                        session_count,
                    ) {
                        runtime.reorder_session(dragged_session_id, target_index)?
                    } else {
                        false
                    };
                    if folder_changed || order_changed {
                        *user_reordered_sessions = true;
                        live_saved_session_slots.clear();
                        Ok(SidebarDragCommitOutcome::Moved)
                    } else {
                        Ok(SidebarDragCommitOutcome::NoOp)
                    }
                }
                SidebarDropTarget::InsertFolderBefore { .. } => Ok(SidebarDragCommitOutcome::NoOp),
            }
        }
    }
}

/// Switches the active workspace Icon Pack to `pack`, clears all live and pending-remote Buddy sprite
/// overrides so every Session flips to `pack` immediately, and keeps `app_settings` and `buddy_picker` in sync.
///
/// Returns `true` when any pack, settings, or override state changed.
fn apply_icon_pack_to_all_state(
    buddies: &mut owo_mux_core::BuddyStateController,
    app_settings: &mut AppSettings,
    buddy_picker: &mut Option<BuddyCharacterPickerState>,
    pending_remote_sessions: &mut [(usize, PersistedSession)],
    pack: IconPackId,
) -> bool {
    let has_live_overrides = buddies.has_any_sprite_overrides();
    let has_pending_overrides = pending_remote_sessions.iter().any(|(_, session)| {
        session.buddy_icon.is_some()
            || session.buddy_species.is_some()
            || session.custom_buddy_id.is_some()
    });
    if buddies.active_pack() == pack
        && app_settings.icon_pack == pack
        && buddies.active_local_pack().is_none()
        && !has_live_overrides
        && !has_pending_overrides
    {
        return false;
    }
    buddies.set_active_pack(pack);
    buddies.clear_all_sprite_overrides();
    app_settings.icon_pack = pack;
    if let Some(picker) = buddy_picker.as_mut() {
        picker.selected_pack = pack;
        picker.custom_tab_selected = false;
        picker.selected_local_pack_id = None;
    }
    for (_, pending) in pending_remote_sessions {
        pending.buddy_icon = None;
        pending.buddy_species = None;
        pending.custom_buddy_id = None;
    }
    true
}

/// Applies `direction` to `runtime`, focusing the previous or next Session with wraparound.
fn apply_session_switch_direction<S: SessionBackend, T: TerminalBackend>(
    runtime: &mut CockpitRuntime<S, T>,
    direction: SessionSwitchDirection,
) -> Option<SessionId> {
    match direction {
        SessionSwitchDirection::Previous => runtime.focus_previous_session(),
        SessionSwitchDirection::Next => runtime.focus_next_session(),
    }
}

/// Returns `true` when `Shift+Click` should extend an existing selection (disabled during Shift-bypass inside mouse-tracking TUIs).
const fn should_extend_selection_on_shift_click(shift: bool, mouse_tracking: bool) -> bool {
    shift && !mouse_tracking
}

/// Converts GPUI modifier flags into platform-neutral `KeyModifiers`.
pub(crate) const fn to_key_modifiers(modifiers: gpui::Modifiers) -> KeyModifiers {
    KeyModifiers {
        control: modifiers.control,
        alt: modifiers.alt,
        shift: modifiers.shift,
        platform: modifiers.platform,
    }
}

/// Maps a GPUI pointer `MouseButton` to a core `TerminalMouseButton` for terminal mouse reporting.
const fn to_terminal_mouse_button(button: MouseButton) -> Option<TerminalMouseButton> {
    match button {
        MouseButton::Left => Some(TerminalMouseButton::Left),
        MouseButton::Middle => Some(TerminalMouseButton::Middle),
        MouseButton::Right => Some(TerminalMouseButton::Right),
        _ => None,
    }
}

/// Formats a compact `"host · folder"` workspace label for the Command Palette footer and File subtitles.
fn format_workspace_target_label(target: &FileIndexTarget) -> String {
    let folder = Path::new(&target.root_dir)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(target.root_dir.as_str());
    format!("{} · {folder}", target.host_id)
}

/// Projects indexed local or remote workspace files into searchable `PaletteItem` rows (`RULE-027`).
fn build_file_palette_items(
    target: &FileIndexTarget,
    index: &WorkspaceFileIndex,
) -> Vec<PaletteItem> {
    let subtitle = format_workspace_target_label(target);
    let is_remote = target.remote_ssh.is_some();
    let host_keywords = if is_remote {
        format!("file remote {}", target.host_id)
    } else {
        format!("file local {}", target.host_id)
    };
    index
        .files
        .iter()
        .enumerate()
        .map(|(idx, relative_path)| PaletteItem {
            id: format!("file:{}:{relative_path}", target.host_id),
            category: PaletteCategory::File,
            title: relative_path.clone(),
            subtitle: subtitle.clone(),
            keywords: host_keywords.clone(),
            shortcut: None,
            default_priority: u32::try_from(idx).unwrap_or(u32::MAX),
            kind: PaletteItemKind::File {
                host_id: target.host_id.clone(),
                root_dir: target.root_dir.clone(),
                relative_path: relative_path.clone(),
                is_remote,
            },
        })
        .collect()
}

/// Resolved right-side workspace layout widths across open Right Drawer and hidden `0 px` states (`RULE-027`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct RightDrawerLayoutWidths {
    /// Clamped logical width in pixels of the open Right Drawer, or `None` when completely hidden.
    open_drawer_width_px: Option<f32>,
    /// Rendered right-edge column width in pixels (`open_drawer_width_px` when open, `0.0` when hidden).
    rendered_panel_width_px: f32,
    /// Right inset in logical pixels reserved for a mounted Artifact `WKWebView` (`0.0` when hidden or on the `Tickets` tab).
    artifact_right_inset_px: f32,
}

/// Resolves the open Right Drawer width, rendered right-edge panel width (`0.0` when hidden),
/// and Artifact `WKWebView` right inset (`0.0` unless the `Artifact` tab is open) from one shared calculation (`RULE-027`).
fn resolve_right_drawer_layout_widths(
    resize: &RightPanelResizeState,
    active_right_tab: Option<RightDrawerTab>,
    viewport_width_px: f32,
    sidebar_width_px: f32,
) -> RightDrawerLayoutWidths {
    let open_drawer_width_px = active_right_tab
        .map(|tab| resize.resolved_width_px(tab, viewport_width_px, sidebar_width_px));
    let rendered_panel_width_px = open_drawer_width_px.unwrap_or(0.0);
    let artifact_right_inset_px = match (active_right_tab, open_drawer_width_px) {
        (Some(RightDrawerTab::Artifact), Some(width_px)) => width_px,
        _ => 0.0,
    };
    RightDrawerLayoutWidths {
        open_drawer_width_px,
        rendered_panel_width_px,
        artifact_right_inset_px,
    }
}

/// One candidate queued in a batched remote SSH artifact existence probe (`#284`).
struct RemoteArtifactProbeItem {
    /// Snapshot of the discovered or archived artifact when the probe was dispatched.
    artifact: DiscoveredArtifact,
    /// `true` when this entry came from the Session's missing archive rather than the visible list.
    is_archived: bool,
    /// Normalized allowlisted remote request used for both probing and cache eviction.
    resolved_request: RemoteArtifactRequest,
}

/// Existence check outcome for a single local file artifact on disk (`#284`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalArtifactExistence {
    /// Local file exists and passes `ArtifactResolver` validation.
    Exists,
    /// Local file was explicitly reported as `ArtifactError::PathNotFound`.
    Missing,
    /// Existence could not be determined safely (relative path without CWD or non-NotFound error); never prune.
    Unknown,
}

/// Summary of local file artifact pruning and restoration performed for one Session (`#284`).
#[derive(Debug, Default)]
struct LocalArtifactReconcileOutcome {
    /// Visible local artifacts pruned and archived because their files no longer existed on disk.
    pruned: Vec<DiscoveredArtifact>,
    /// Number of previously archived local artifacts restored because their files exist again.
    restored_count: usize,
}

/// Builds the subprocess `Command` for an add-on lifecycle action, disabling Homebrew auto-updates and env hints for `brew`.
fn build_addon_lifecycle_process(
    resolved_program: &Path,
    program_name: &str,
    args: &[&str],
) -> std::process::Command {
    let mut command = std::process::Command::new(resolved_program);
    command.args(args);
    if program_name == "brew"
        || resolved_program
            .file_name()
            .is_some_and(|name| name == "brew")
    {
        command
            .env("HOMEBREW_NO_AUTO_UPDATE", "1")
            .env("HOMEBREW_NO_ENV_HINTS", "1");
    }
    command
}

/// Searches `PATH` and standard macOS Homebrew binary prefixes for an executable named `program` (zero shell interpolation).
fn resolve_executable_path(program: &str, fallback_dirs: &[&str]) -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(program);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    for dir in fallback_dirs {
        let candidate = Path::new(dir).join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Returns `true` when `path` is a regular file with at least one executable permission bit set.
fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Checks whether a local `DiscoveredArtifactTarget::FilePath` exists on disk using `ArtifactResolver` (`RULE-027`, `#284`).
fn check_local_artifact_existence(raw_path: &str, session_cwd: Option<&str>) -> LocalArtifactExistence {
    let resolved_path = resolve_relative_artifact_path(raw_path, session_cwd);
    if !resolved_path.starts_with('/') && !resolved_path.starts_with("~/") {
        return LocalArtifactExistence::Unknown;
    }
    match ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlFile(resolved_path)) {
        Ok(_) => LocalArtifactExistence::Exists,
        Err(ArtifactError::PathNotFound { .. }) => LocalArtifactExistence::Missing,
        Err(_) => LocalArtifactExistence::Unknown,
    }
}

/// Reconciles local `FilePath` artifacts for `session_id`: prunes missing visible files into the missing archive and restores archived files that exist again (`#284`).
fn reconcile_local_session_artifacts<S: SessionBackend, T: TerminalBackend>(
    runtime: &mut CockpitRuntime<S, T>,
    session_id: SessionId,
) -> LocalArtifactReconcileOutcome {
    let Some(session) = runtime.controller().session(session_id) else {
        return LocalArtifactReconcileOutcome::default();
    };
    let local_host_id = runtime.local_host_id().clone();
    let session_cwd = session.working_directory.clone();

    let missing_keys: Vec<String> = runtime
        .session_artifacts(session_id)
        .iter()
        .filter(|item| !item.is_remote_file && item.host_id == local_host_id)
        .filter_map(|item| match &item.target {
            DiscoveredArtifactTarget::FilePath(path)
                if check_local_artifact_existence(path, session_cwd.as_deref())
                    == LocalArtifactExistence::Missing =>
            {
                Some(item.dedup_key.clone())
            }
            _ => None,
        })
        .collect();

    let to_restore: Vec<DiscoveredArtifact> = runtime
        .missing_session_artifacts(session_id)
        .iter()
        .filter(|item| !item.is_remote_file && item.host_id == local_host_id)
        .filter(|item| match &item.target {
            DiscoveredArtifactTarget::FilePath(path) => {
                check_local_artifact_existence(path, session_cwd.as_deref())
                    == LocalArtifactExistence::Exists
            }
            _ => false,
        })
        .cloned()
        .collect();

    let mut outcome = LocalArtifactReconcileOutcome::default();
    for dedup_key in missing_keys {
        if let Some(removed) = runtime.prune_missing_session_artifact(session_id, &dedup_key) {
            outcome.pruned.push(removed);
        }
    }
    for artifact in to_restore {
        if runtime.restore_session_artifact(artifact) {
            outcome.restored_count = outcome.restored_count.saturating_add(1);
        }
    }
    outcome
}

/// Returns `true` only when the main window is active, no modal or Buddy picker is open, and the Artifacts drawer tab is visible (`RULE-024`, `RULE-027`).
const fn should_allow_artifact_hover_preview(
    window_is_active: bool,
    has_open_modal_overlay: bool,
    buddy_picker_open: bool,
    artifact_panel_visible: bool,
) -> bool {
    window_is_active && !has_open_modal_overlay && !buddy_picker_open && artifact_panel_visible
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{SimSessionBackend, SimTerminalBackend, save_sessions_state_atomic};

    use super::*;

    type SimRuntime = CockpitRuntime<SimSessionBackend, SimTerminalBackend>;

    /// Builds an in-memory `CockpitRuntime` backed by simulated Session and Terminal ports.
    fn build_sim_runtime() -> Result<SimRuntime, CoreError> {
        let initial_size = TerminalSize::new(80, 24, 8, 16)?;
        Ok(CockpitRuntime::new(
            Host::local(HostId::new("local"), "Local"),
            SimSessionBackend::new(),
            initial_size,
            |size| Ok(SimTerminalBackend::new(size)),
        ))
    }

    /// Constructs `KeyModifiers` with explicit flags for table-driven shortcut tests.
    const fn key_modifiers(platform: bool, control: bool, alt: bool, shift: bool) -> KeyModifiers {
        KeyModifiers {
            control,
            alt,
            shift,
            platform,
        }
    }

    /// Verifies `Cmd+Up` and `Cmd+Down` resolve to `Previous` and `Next` Session switching.
    #[test]
    fn cmd_up_and_down_resolve_to_previous_and_next() {
        let cmd_only = key_modifiers(true, false, false, false);
        assert_eq!(
            resolve_session_switch_shortcut("up", cmd_only),
            Some(SessionSwitchDirection::Previous)
        );
        assert_eq!(
            resolve_session_switch_shortcut("down", cmd_only),
            Some(SessionSwitchDirection::Next)
        );
    }

    /// Verifies legacy `Cmd+Option+Up` and `Cmd+Option+Down` shortcuts continue to resolve.
    #[test]
    fn cmd_option_up_and_down_resolve_to_previous_and_next() {
        let cmd_option = key_modifiers(true, false, true, false);
        assert_eq!(
            resolve_session_switch_shortcut("up", cmd_option),
            Some(SessionSwitchDirection::Previous)
        );
        assert_eq!(
            resolve_session_switch_shortcut("down", cmd_option),
            Some(SessionSwitchDirection::Next)
        );
    }

    /// Verifies plain arrows, non-Cmd modifiers, `Cmd+Ctrl`, `Cmd+Shift`, and unrelated keys do not switch Sessions.
    #[test]
    fn non_session_switch_shortcuts_resolve_to_none() {
        let rejected_cases = [
            ("up", key_modifiers(false, false, false, false)),
            ("down", key_modifiers(false, false, false, false)),
            ("up", key_modifiers(false, false, true, false)),
            ("down", key_modifiers(false, false, true, false)),
            ("up", key_modifiers(false, true, false, false)),
            ("down", key_modifiers(false, true, false, false)),
            ("up", key_modifiers(false, false, false, true)),
            ("down", key_modifiers(false, false, false, true)),
            ("up", key_modifiers(true, true, false, false)),
            ("down", key_modifiers(true, true, false, false)),
            ("up", key_modifiers(true, false, false, true)),
            ("down", key_modifiers(true, false, false, true)),
            ("up", key_modifiers(true, true, true, false)),
            ("down", key_modifiers(true, false, true, true)),
            ("left", key_modifiers(true, false, false, false)),
            ("right", key_modifiers(true, false, false, false)),
            ("n", key_modifiers(true, false, false, false)),
            ("left", key_modifiers(true, false, true, false)),
            ("n", key_modifiers(true, false, true, false)),
        ];

        for (key, modifiers) in rejected_cases {
            assert_eq!(
                resolve_session_switch_shortcut(key, modifiers),
                None,
                "expected ({key:?}, {modifiers:?}) to resolve to None"
            );
        }
    }

    /// Verifies end-to-end `Cmd+Up`/`Cmd+Down` and `Cmd+Option+Up`/`Cmd+Option+Down` Session wraparound,
    /// empty and single-session safety, and plain arrow forwarding to the active PTY without changing active focus.
    #[test]
    fn session_switch_shortcuts_wrap_and_plain_arrows_forward_to_active_pty()
    -> Result<(), CoreError> {
        let mut runtime = build_sim_runtime()?;

        assert_eq!(
            apply_session_switch_direction(&mut runtime, SessionSwitchDirection::Previous),
            None
        );
        assert_eq!(
            apply_session_switch_direction(&mut runtime, SessionSwitchDirection::Next),
            None
        );

        let s1 = runtime.spawn_local_session("one".into(), None)?;
        assert_eq!(
            apply_session_switch_direction(&mut runtime, SessionSwitchDirection::Previous),
            Some(s1)
        );
        assert_eq!(
            apply_session_switch_direction(&mut runtime, SessionSwitchDirection::Next),
            Some(s1)
        );
        assert_eq!(runtime.controller().active_session_id(), Some(s1));

        let s2 = runtime.spawn_local_session("two".into(), None)?;
        let s3 = runtime.spawn_local_session("three".into(), None)?;
        runtime.focus_session(s1)?;
        assert_eq!(runtime.controller().active_session_id(), Some(s1));

        let cmd_only = key_modifiers(true, false, false, false);
        let cmd_option = key_modifiers(true, false, true, false);
        let plain = key_modifiers(false, false, false, false);

        for (key, modifiers, expected_id) in [
            ("up", cmd_only, s3),
            ("up", cmd_only, s2),
            ("up", cmd_only, s1),
            ("down", cmd_only, s2),
            ("down", cmd_only, s3),
            ("down", cmd_only, s1),
            ("up", cmd_option, s3),
            ("down", cmd_option, s1),
        ] {
            let direction = resolve_session_switch_shortcut(key, modifiers)
                .ok_or_else(|| CoreError::backend("test", "shortcut did not resolve"))?;
            assert_eq!(
                apply_session_switch_direction(&mut runtime, direction),
                Some(expected_id)
            );
            assert_eq!(runtime.controller().active_session_id(), Some(expected_id));
        }

        assert_eq!(resolve_session_switch_shortcut("up", plain), None);
        assert_eq!(resolve_session_switch_shortcut("down", plain), None);

        let sent_up = runtime.send_key_to_active(&TerminalKeyInput {
            key: "up".into(),
            key_char: None,
            modifiers: plain,
        })?;
        let sent_down = runtime.send_key_to_active(&TerminalKeyInput {
            key: "down".into(),
            key_char: None,
            modifiers: plain,
        })?;
        assert!(sent_up);
        assert!(sent_down);
        assert_eq!(runtime.controller().active_session_id(), Some(s1));
        assert_eq!(
            runtime.session_backend().written_input(s1),
            Some(&b"\x1b[A\x1b[B"[..])
        );

        Ok(())
    }

    /// Verifies `Cmd+Shift+V` resolves as the ambient sliver toggle while `Cmd+V`, plain `v`, and other chords do not.
    #[test]
    fn ambient_toggle_shortcut_matches_only_cmd_shift_v() {
        let cmd_shift = key_modifiers(true, false, false, true);
        assert!(resolve_ambient_toggle_shortcut("v", cmd_shift));
        assert!(resolve_ambient_toggle_shortcut("V", cmd_shift));

        let rejected = [
            ("v", key_modifiers(false, false, false, false)),
            ("v", key_modifiers(true, false, false, false)),
            ("v", key_modifiers(true, true, false, true)),
            ("v", key_modifiers(true, false, true, true)),
            ("v", key_modifiers(false, false, false, true)),
            ("a", cmd_shift),
            ("t", cmd_shift),
        ];
        for (key, modifiers) in rejected {
            assert!(
                !resolve_ambient_toggle_shortcut(key, modifiers),
                "expected ({key:?}, {modifiers:?}) not to trigger ambient toggle"
            );
        }
    }

    /// Verifies Shift bypass inside mouse-tracking TUIs starts fresh local selections rather than extending old ones.
    #[test]
    fn shift_bypass_disables_shift_selection_extension_inside_mouse_tracking_tuis() {
        assert!(should_extend_selection_on_shift_click(true, false));
        assert!(!should_extend_selection_on_shift_click(false, false));
        assert!(!should_extend_selection_on_shift_click(true, true));
        assert!(!should_extend_selection_on_shift_click(false, true));
    }

    /// Verifies `Cmd+\` resolves as the Left Sidebar toggle shortcut while plain `\` and extra modifiers do not.
    #[test]
    fn cmd_backslash_resolves_toggle_sidebar_shortcut_and_rejects_other_combinations() {
        assert!(is_toggle_sidebar_shortcut(
            "\\",
            key_modifiers(true, false, false, false),
        ));

        for (key, modifiers) in [
            ("\\", key_modifiers(false, false, false, false)),
            ("\\", key_modifiers(true, false, false, true)),
            ("\\", key_modifiers(true, true, false, false)),
            ("\\", key_modifiers(true, false, true, false)),
            ("b", key_modifiers(true, false, false, false)),
            ("/", key_modifiers(true, false, false, false)),
        ] {
            assert!(
                !is_toggle_sidebar_shortcut(key, modifiers),
                "expected ({key:?}, {modifiers:?}) not to toggle Sidebar"
            );
        }
    }

    /// Verifies `PanelSlot::Sidebar` cannot be hidden, `Expanded <-> Condensed` transitions dismiss incompatible
    /// overlays, and inline Buddy polling stays active while the Sidebar remains visible.
    #[test]
    fn sidebar_never_hides_and_mode_transitions_dismiss_incompatible_overlays()
    -> Result<(), CoreError> {
        let mut runtime = build_sim_runtime()?;
        let mut buddies = BuddiesSliverState::new();
        let s1 = runtime.spawn_local_session("one".into(), None)?;
        let _s2 = runtime.spawn_local_session("two".into(), None)?;
        runtime.focus_session(s1)?;

        assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));
        assert!(buddies.poll_frame_changed_if_visible(runtime.controller(), true, None, 0));

        assert_eq!(
            runtime.toggle_panel(PanelSlot::Sidebar),
            Err(CoreError::backend(
                "set panel visibility",
                "Left Sessions Sidebar cannot be hidden",
            ))
        );
        assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));
        assert!(buddies.poll_frame_changed_if_visible(runtime.controller(), true, None, 500));

        let mut sidebar_rename = Some(InlineSidebarRename::for_session(s1, "one"));
        let mut sidebar_context_menu = Some((
            SidebarContextMenuTarget::Session(s1),
            Point::new(px(24.0), px(48.0)),
        ));
        dismiss_sidebar_overlays_for_mode(
            SidebarMode::Condensed,
            &mut sidebar_rename,
            &mut sidebar_context_menu,
        );
        assert!(sidebar_rename.is_none());
        assert!(sidebar_context_menu.is_none());

        Ok(())
    }

    #[test]
    fn buddy_picker_key_handling_dismisses_on_escape_blocks_typing_and_passes_cmd_shortcuts() {
        let mut buddy_picker = Some(BuddyCharacterPickerState {
            session_id: SessionId::new(1),
            anchor_y_px: 120.0,
            selected_pack: IconPackId::OwOStandard,
            custom_tab_selected: false,
            selected_local_pack_id: None,
        });

        assert_eq!(
            handle_buddy_picker_key(
                &mut buddy_picker,
                "\\",
                key_modifiers(true, false, false, false),
            ),
            BuddyPickerKeyOutcome::PassThrough
        );
        assert!(buddy_picker.is_some());

        for (key, modifiers) in [
            ("a", key_modifiers(false, false, false, false)),
            ("enter", key_modifiers(false, false, false, false)),
            ("c", key_modifiers(false, true, false, false)),
            ("escape", key_modifiers(false, true, false, false)),
            ("escape", key_modifiers(false, false, true, false)),
            ("escape", key_modifiers(false, false, false, true)),
        ] {
            assert_eq!(
                handle_buddy_picker_key(&mut buddy_picker, key, modifiers),
                BuddyPickerKeyOutcome::Consumed,
                "expected ({key:?}, {modifiers:?}) to be consumed without reaching PTY"
            );
            assert!(buddy_picker.is_some());
        }

        assert_eq!(
            handle_buddy_picker_key(
                &mut buddy_picker,
                "escape",
                key_modifiers(false, false, false, false),
            ),
            BuddyPickerKeyOutcome::Dismissed
        );
        assert!(buddy_picker.is_none());

        assert_eq!(
            handle_buddy_picker_key(
                &mut buddy_picker,
                "escape",
                key_modifiers(false, false, false, false),
            ),
            BuddyPickerKeyOutcome::PassThrough
        );
    }

    #[test]
    fn sort_discovered_panes_and_titles_preserve_persisted_order_and_clean_local_names() {
        let local = HostId::new("local");
        let devbox = HostId::new("devbox");
        let persisted = vec![
            (
                2usize,
                PersistedSession {
                    host_id: local.clone(),
                    title: "Frontend".into(),
                    working_directory: None,
                    linked_ticket_id: None,
                    buddy_species: None,
                    buddy_icon: None,
                    custom_buddy_id: None,
                    buddy_note: None,
                    active: true,
                    tmux_pane_id: Some("%0".into()),
                    folder_id: None,
                    agent_profile: None,
                },
            ),
            (
                0usize,
                PersistedSession {
                    host_id: local.clone(),
                    title: "Backend".into(),
                    working_directory: None,
                    linked_ticket_id: None,
                    buddy_species: None,
                    buddy_icon: None,
                    custom_buddy_id: None,
                    buddy_note: None,
                    active: false,
                    tmux_pane_id: Some("%5".into()),
                    folder_id: None,
                    agent_profile: None,
                },
            ),
        ];

        let make_pane = |host_id: &HostId, session_name: &str, window_name: &str, pane_id: &str| {
            crate::remote_tmux::DiscoveredRemotePane {
                host_id: host_id.clone(),
                pane: owo_mux_core::TmuxPaneInfo {
                    session_id: "$0".into(),
                    session_name: session_name.into(),
                    window_id: "@0".into(),
                    window_name: window_name.into(),
                    pane_id: pane_id.into(),
                    working_directory: None,
                    is_dead: false,
                    dead_status: None,
                    dead_signal: None,
                    pane_pid: Some(100),
                    current_command: Some("zsh".into()),
                    pane_title: None,
                },
            }
        };

        let mut discovered = vec![
            make_pane(&local, "owo-mux-local", "zsh", "%0"),
            make_pane(&local, "owo-mux-local", "zsh", "%9"),
            make_pane(&local, "owo-mux-local", "zsh", "%5"),
        ];
        sort_discovered_panes_by_persisted_order(&mut discovered, &persisted);
        let ordered_ids: Vec<&str> = discovered
            .iter()
            .map(|entry| entry.pane.pane_id.as_str())
            .collect();
        assert_eq!(ordered_ids, vec!["%5", "%0", "%9"]);

        assert_eq!(
            resolve_adopted_pane_title(&discovered[0], &local, Some(&persisted[1].1)),
            "Backend"
        );
        assert_eq!(
            resolve_adopted_pane_title(&discovered[2], &local, None),
            "zsh"
        );
        let remote_pane = make_pane(&devbox, "work", "claude", "%3");
        assert_eq!(
            resolve_adopted_pane_title(&remote_pane, &local, None),
            "work:claude"
        );
    }

    #[test]
    fn attach_tmux_pane_id_enriches_list_sessions_and_single_session_json() -> Result<(), CoreError>
    {
        let mut runtime = build_sim_runtime()?;
        let s1 = runtime.spawn_local_session("Local".into(), None)?;
        let s2 = runtime.spawn_local_session("Fallback".into(), None)?;
        let buddies = owo_mux_core::BuddyStateController::new();

        let mut list_payload = execute_list_sessions(runtime.controller(), &buddies, 0, None, None);
        attach_tmux_pane_ids_to_session_list(&mut list_payload, |id| {
            if id == s1 { Some("%0".into()) } else { None }
        });

        let sessions = list_payload
            .as_object()
            .and_then(|obj| obj.get("sessions"))
            .and_then(JsonValue::as_array)
            .ok_or_else(|| CoreError::backend("test", "missing sessions array"))?;
        assert_eq!(sessions.len(), 2);
        assert_eq!(
            sessions[0]
                .as_object()
                .and_then(|obj| obj.get("tmux_pane_id")),
            Some(&JsonValue::String("%0".into()))
        );
        assert_eq!(
            sessions[1]
                .as_object()
                .and_then(|obj| obj.get("tmux_pane_id")),
            Some(&JsonValue::Null)
        );

        let mut single_payload = execute_get_session_status(runtime.controller(), &buddies, 0, s2)
            .map_err(|err| CoreError::backend("test", err.to_string()))?;
        attach_tmux_pane_id_to_session_object(&mut single_payload, Some("%7".into()));
        assert_eq!(
            single_payload
                .as_object()
                .and_then(|obj| obj.get("tmux_pane_id")),
            Some(&JsonValue::String("%7".into()))
        );
        Ok(())
    }

    #[test]
    fn are_all_tmux_hosts_synced_requires_every_configured_tmux_host() -> Result<(), CoreError> {
        let local = HostId::new("local");
        let devbox = HostId::new("devbox");

        let empty_adopted = HashSet::new();
        assert!(are_all_tmux_hosts_synced(&[], &empty_adopted));

        let configured = vec![local.clone(), devbox.clone()];
        assert!(!are_all_tmux_hosts_synced(&configured, &empty_adopted));

        let mut partial = HashSet::new();
        partial.insert(local.clone());
        assert!(!are_all_tmux_hosts_synced(&configured, &partial));

        partial.insert(devbox.clone());
        assert!(are_all_tmux_hosts_synced(&configured, &partial));

        struct IdleTmuxTransport;
        impl crate::remote_tmux::TmuxTransport for IdleTmuxTransport {
            fn connect(
                &mut self,
            ) -> Result<crate::remote_tmux::TmuxTransportConnection, CoreError> {
                Err(CoreError::backend("idle test transport", "offline"))
            }
        }

        let pty_only = MultiHostSessionBackend::new(
            local.clone(),
            crate::local_pty::LocalPtySessionBackend::new(),
        );
        assert!(pty_only.configured_tmux_host_ids().is_empty());

        let local_cfg =
            owo_mux_core::LocalHostConfig::new(local.clone(), "Local").map_err(CoreError::from)?;
        let local_tmux = RemoteTmuxSessionBackend::with_local_transport(
            &local_cfg,
            IdleTmuxTransport,
            Duration::from_secs(30),
            Duration::from_secs(30),
        )?;
        let remote_cfg = owo_mux_core::RemoteHostConfig::new(devbox.clone(), "Dev Box", "devbox")
            .map_err(CoreError::from)?;
        let remote_tmux = RemoteTmuxSessionBackend::with_transport(
            remote_cfg,
            IdleTmuxTransport,
            Duration::from_secs(30),
            Duration::from_secs(30),
        )?;
        let mut with_both = MultiHostSessionBackend::with_local_backend(
            local.clone(),
            LocalSessionBackend::Tmux(local_tmux),
        );
        with_both.add_remote_host(devbox.clone(), remote_tmux);
        assert_eq!(with_both.configured_tmux_host_ids(), vec![local, devbox]);
        Ok(())
    }

    /// RAII temporary file guard removing a test fixture file on drop.
    struct TempFileGuard(PathBuf);
    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// Offline `TmuxTransport` fixture that always fails connect cleanly without touching SSH or local `tmux`.
    struct IdleTestTransport;
    impl crate::remote_tmux::TmuxTransport for IdleTestTransport {
        fn connect(&mut self) -> Result<crate::remote_tmux::TmuxTransportConnection, CoreError> {
            Err(CoreError::backend("idle test transport", "offline"))
        }
    }

    /// One-shot scripted `TmuxTransport` fixture backed by in-memory channels (`RULE-027`).
    struct OneShotTestTransport(
        std::sync::Mutex<Option<crate::remote_tmux::TmuxTransportConnection>>,
    );

    impl OneShotTestTransport {
        /// Builds a one-shot transport together with `(wire_tx, cmd_rx)` channels for scripted `tmux -C` exchanges.
        fn pair() -> (Self, mpsc::Sender<Vec<u8>>, mpsc::Receiver<String>) {
            use std::io::{self, Read, Write};

            struct ChannelReader {
                rx: mpsc::Receiver<Vec<u8>>,
                buf: Vec<u8>,
                pos: usize,
            }
            impl Read for ChannelReader {
                fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                    if self.pos < self.buf.len() {
                        let count = (self.buf.len() - self.pos).min(out.len());
                        out[..count].copy_from_slice(&self.buf[self.pos..self.pos + count]);
                        self.pos += count;
                        return Ok(count);
                    }
                    match self.rx.recv() {
                        Ok(chunk) if chunk.is_empty() => Ok(0),
                        Ok(chunk) => {
                            self.buf = chunk;
                            self.pos = 0;
                            let count = self.buf.len().min(out.len());
                            out[..count].copy_from_slice(&self.buf[..count]);
                            self.pos = count;
                            Ok(count)
                        }
                        Err(_) => Ok(0),
                    }
                }
            }

            struct ChannelWriter {
                tx: mpsc::Sender<String>,
                pending: String,
            }
            impl Write for ChannelWriter {
                fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                    self.pending.push_str(&String::from_utf8_lossy(buf));
                    while let Some(newline) = self.pending.find('\n') {
                        let line: String = self.pending.drain(..=newline).collect();
                        self.tx
                            .send(line)
                            .map_err(|err| io::Error::new(io::ErrorKind::BrokenPipe, err))?;
                    }
                    Ok(buf.len())
                }
                fn flush(&mut self) -> io::Result<()> {
                    Ok(())
                }
            }

            let (wire_tx, wire_rx) = mpsc::channel::<Vec<u8>>();
            let (cmd_tx, cmd_rx) = mpsc::channel::<String>();
            let shutdown_tx = wire_tx.clone();
            let transport = Self(std::sync::Mutex::new(Some(
                crate::remote_tmux::TmuxTransportConnection {
                    stdin: Box::new(ChannelWriter {
                        tx: cmd_tx,
                        pending: String::new(),
                    }),
                    stdout: Box::new(ChannelReader {
                        rx: wire_rx,
                        buf: Vec::new(),
                        pos: 0,
                    }),
                    shutdown: Box::new(move || {
                        let _ = shutdown_tx.send(Vec::new());
                    }),
                },
            )));
            (transport, wire_tx, cmd_rx)
        }
    }

    impl crate::remote_tmux::TmuxTransport for OneShotTestTransport {
        fn connect(&mut self) -> Result<crate::remote_tmux::TmuxTransportConnection, CoreError> {
            self.0
                .lock()
                .map_err(|_| CoreError::backend("oneshot transport", "poisoned"))?
                .take()
                .ok_or_else(|| CoreError::backend("oneshot transport", "exhausted"))
        }
    }

    /// Sends a scripted `tmux -C` wire payload and propagates channel closure as a `CoreError` (`RULE-025`).
    fn send_test_wire(wire_tx: &mpsc::Sender<Vec<u8>>, payload: &str) -> Result<(), CoreError> {
        wire_tx
            .send(payload.as_bytes().to_vec())
            .map_err(|err| CoreError::backend("send test wire", err.to_string()))
    }

    #[test]
    fn restore_startup_sessions_skips_duplicate_local_spawn_when_local_tmux_is_active()
    -> Result<(), CoreError> {
        let local_cfg = owo_mux_core::LocalHostConfig::new(HostId::new("local"), "Local")
            .map_err(CoreError::from)?;
        let local_tmux = RemoteTmuxSessionBackend::with_local_transport(
            &local_cfg,
            IdleTestTransport,
            Duration::from_secs(30),
            Duration::from_secs(30),
        )?;
        let multi = MultiHostSessionBackend::with_local_backend(
            local_cfg.id.clone(),
            LocalSessionBackend::Tmux(local_tmux),
        );
        let size = TerminalSize::new(80, 24, 8, 16)?;
        let mut runtime = CockpitRuntime::new(
            local_cfg.to_host(),
            AppSessionBackend::live(multi),
            size,
            AppTerminalBackend::new_live,
        );
        let mut buddies = BuddiesSliverState::new();
        let mut last_error = None;

        let temp_path =
            std::env::temp_dir().join(format!("owo-mux-test-restore-{}.json", std::process::id()));
        let _temp_guard = TempFileGuard(temp_path.clone());
        let saved_state = owo_mux_core::PersistedSessionsState {
            sessions: vec![
                PersistedSession {
                    host_id: HostId::new("local"),
                    title: "zsh #4".into(),
                    working_directory: Some("/tmp".into()),
                    linked_ticket_id: None,
                    buddy_species: None,
                    buddy_icon: None,
                    custom_buddy_id: None,
                    buddy_note: None,
                    active: true,
                    tmux_pane_id: Some("%0".into()),
                    folder_id: None,
                    agent_profile: None,
                },
                PersistedSession {
                    host_id: HostId::new("local"),
                    title: "Legacy PTY".into(),
                    working_directory: Some("/tmp".into()),
                    linked_ticket_id: None,
                    buddy_species: None,
                    buddy_icon: None,
                    custom_buddy_id: None,
                    buddy_note: None,
                    active: false,
                    tmux_pane_id: None,
                    folder_id: None,
                    agent_profile: None,
                },
            ],
            folders: Vec::new(),
            sidebar_mode: SidebarMode::Condensed,
            dismissed_remote_panes: BTreeMap::new(),
        };
        save_sessions_state_atomic(&temp_path, &saved_state)
            .map_err(|err| CoreError::backend("save test sessions", err.to_string()))?;

        let builtin_agents = AgentRegistry::builtin();
        let RestoredStartupSessions {
            pending_remote_sessions: mut pending,
            live_saved_session_slots: live_slots,
            next_session_label_number: next_label,
            sidebar_mode: restored_sidebar_mode,
            dismissed_remote_panes: _,
            saved_remote_roster_hosts: _,
            startup_fallback_shell_pending: _,
            restored_custom_buddies: _,
        } = restore_startup_sessions(
            &mut runtime,
            &mut buddies,
            load_startup_sessions_state(Some(&temp_path)),
            StartupRestoreOptions {
                home_dir: Some("/tmp"),
                default_sidebar_mode: SidebarMode::Expanded,
                agents: &builtin_agents,
                dangerously_skip_permissions: false,
            },
            &mut last_error,
        );

        assert_eq!(last_error, None);
        assert_eq!(restored_sidebar_mode, SidebarMode::Condensed);
        assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));
        assert!(runtime.controller().sessions().is_empty());
        assert!(live_slots.is_empty());
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].0, 0);
        assert_eq!(pending[0].1.tmux_pane_id.as_deref(), Some("%0"));
        assert_eq!(pending[1].0, 1);
        assert_eq!(pending[1].1.tmux_pane_id, None);
        let legacy = take_first_legacy_local_persisted(&mut pending, &HostId::new("local"));
        assert_eq!(
            legacy
                .as_ref()
                .map(|(slot, entry)| (*slot, entry.title.as_str())),
            Some((1, "Legacy PTY"))
        );
        assert_eq!(next_label, 5);

        std::fs::write(
            &temp_path,
            r#"{"version":1,"sidebar_mode":"hidden","sessions":[]}"#,
        )
        .map_err(|err| CoreError::backend("write legacy hidden sessions", err.to_string()))?;
        let restored_hidden = restore_startup_sessions(
            &mut runtime,
            &mut buddies,
            load_startup_sessions_state(Some(&temp_path)),
            StartupRestoreOptions {
                home_dir: Some("/tmp"),
                default_sidebar_mode: SidebarMode::Expanded,
                agents: &builtin_agents,
                dangerously_skip_permissions: false,
            },
            &mut last_error,
        );
        assert_eq!(last_error, None);
        assert_eq!(restored_hidden.sidebar_mode, SidebarMode::Condensed);
        assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));

        let missing_path = temp_path.with_file_name("missing-sessions.json");
        let restored_missing = restore_startup_sessions(
            &mut runtime,
            &mut buddies,
            load_startup_sessions_state(Some(&missing_path)),
            StartupRestoreOptions {
                home_dir: Some("/tmp"),
                default_sidebar_mode: SidebarMode::Condensed,
                agents: &builtin_agents,
                dangerously_skip_permissions: false,
            },
            &mut last_error,
        );
        assert_eq!(last_error, None);
        assert_eq!(restored_missing.sidebar_mode, SidebarMode::Condensed);
        assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));
        Ok(())
    }

    #[test]
    fn restore_startup_sessions_skips_default_local_zsh_when_remote_sessions_are_pending()
    -> Result<(), CoreError> {
        let mbp = HostId::new("local");
        let mini = HostId::new("devbox");
        let mut multi = MultiHostSessionBackend::new(
            mbp.clone(),
            crate::local_pty::LocalPtySessionBackend::new(),
        );
        let remote_cfg = owo_mux_core::RemoteHostConfig::new(mini.clone(), "Dev Box", "devbox")
            .map_err(CoreError::from)?;
        let remote_tmux = RemoteTmuxSessionBackend::with_transport(
            remote_cfg.clone(),
            IdleTestTransport,
            Duration::from_secs(30),
            Duration::from_secs(30),
        )?;
        multi.add_remote_host(mini.clone(), remote_tmux);

        let size = TerminalSize::new(80, 24, 8, 16)?;
        let mut runtime = CockpitRuntime::new(
            Host::local(mbp, "MacBook Pro"),
            AppSessionBackend::live(multi),
            size,
            AppTerminalBackend::new_live,
        );
        runtime.register_host(remote_cfg.to_host())?;
        let mut buddies = BuddiesSliverState::new();
        let mut last_error = None;

        let temp_path = std::env::temp_dir().join(format!(
            "owo-mux-test-remote-only-restore-{}.json",
            std::process::id()
        ));
        let _temp_guard = TempFileGuard(temp_path.clone());
        std::fs::write(
            &temp_path,
            r#"{"version":1,"sidebar_mode":"expanded","sessions":[{"host_id":"devbox","title":"Dev Box Agent","working_directory":"/workspace","active":true,"tmux_pane_id":"%7"}]}"#,
        )
        .map_err(|err| CoreError::backend("write remote-only sessions", err.to_string()))?;

        let builtin_agents = AgentRegistry::builtin();
        let restored = restore_startup_sessions(
            &mut runtime,
            &mut buddies,
            load_startup_sessions_state(Some(&temp_path)),
            StartupRestoreOptions {
                home_dir: Some("/tmp"),
                default_sidebar_mode: SidebarMode::Expanded,
                agents: &builtin_agents,
                dangerously_skip_permissions: false,
            },
            &mut last_error,
        );

        assert_eq!(last_error, None);
        assert!(
            runtime.controller().sessions().is_empty(),
            "must not spawn an extra local zsh when saved remote sessions are pending"
        );
        assert_eq!(restored.pending_remote_sessions.len(), 1);
        assert_eq!(
            restored.pending_remote_sessions[0]
                .1
                .tmux_pane_id
                .as_deref(),
            Some("%7")
        );
        assert!(restored.startup_fallback_shell_pending);
        assert!(restored.saved_remote_roster_hosts.contains(&mini));
        Ok(())
    }

    #[test]
    fn should_bootstrap_local_tmux_session_defers_when_remote_sessions_or_adopters_exist() {
        let mbp = HostId::new("local");
        let mini = HostId::new("devbox");
        let no_remotes = HashSet::new();
        let with_mini = HashSet::from([mini.clone()]);

        assert!(should_bootstrap_local_tmux_session(
            None,
            &mbp,
            &no_remotes,
            false
        ));
        assert!(!should_bootstrap_local_tmux_session(
            None, &mbp, &with_mini, true
        ));
        assert!(should_bootstrap_local_tmux_session(
            None, &mbp, &with_mini, false
        ));

        let remote_only = PersistedSessionsState {
            sessions: vec![PersistedSession {
                host_id: mini.clone(),
                title: "Mini".into(),
                working_directory: None,
                linked_ticket_id: None,
                buddy_species: None,
                buddy_icon: None,
                custom_buddy_id: None,
                buddy_note: None,
                active: true,
                tmux_pane_id: Some("%1".into()),
                folder_id: None,
                agent_profile: None,
            }],
            folders: Vec::new(),
            sidebar_mode: SidebarMode::Expanded,
            dismissed_remote_panes: BTreeMap::new(),
        };
        assert!(!should_bootstrap_local_tmux_session(
            Some(&remote_only),
            &mbp,
            &with_mini,
            false
        ));

        let with_local = PersistedSessionsState {
            sessions: vec![
                PersistedSession {
                    host_id: mbp.clone(),
                    title: "Local".into(),
                    working_directory: None,
                    linked_ticket_id: None,
                    buddy_species: None,
                    buddy_icon: None,
                    custom_buddy_id: None,
                    buddy_note: None,
                    active: true,
                    tmux_pane_id: Some("%0".into()),
                    folder_id: None,
                    agent_profile: None,
                },
                remote_only.sessions[0].clone(),
            ],
            folders: Vec::new(),
            sidebar_mode: SidebarMode::Expanded,
            dismissed_remote_panes: BTreeMap::new(),
        };
        assert!(should_bootstrap_local_tmux_session(
            Some(&with_local),
            &mbp,
            &with_mini,
            true
        ));
    }

    #[test]
    fn reconcile_remote_adoption_preserves_saved_order_skips_unrelated_and_supports_close_and_reattach()
    -> Result<(), CoreError> {
        let (transport, wire_tx, cmd_rx) = OneShotTestTransport::pair();
        let mbp = HostId::new("local");
        let mini = HostId::new("devbox");
        let remote_cfg = owo_mux_core::RemoteHostConfig::new(mini.clone(), "Dev Box", "devbox")
            .map_err(CoreError::from)?;
        let remote_tmux = RemoteTmuxSessionBackend::with_transport(
            remote_cfg.clone(),
            transport,
            Duration::from_secs(30),
            Duration::from_secs(30),
        )?;
        let mut multi = MultiHostSessionBackend::new(
            mbp.clone(),
            crate::local_pty::LocalPtySessionBackend::new(),
        );
        multi.add_remote_host(mini.clone(), remote_tmux);

        let size = TerminalSize::new(80, 24, 8, 16)?;
        let mut runtime = CockpitRuntime::new(
            Host::local(mbp, "MacBook Pro"),
            AppSessionBackend::live(multi),
            size,
            AppTerminalBackend::new_live,
        );
        runtime.register_host(remote_cfg.to_host())?;
        let mut buddies = BuddiesSliverState::new();
        let mut last_error = None;

        let temp_path = std::env::temp_dir().join(format!(
            "owo-mux-test-remote-roster-{}.json",
            std::process::id()
        ));
        let _temp_guard = TempFileGuard(temp_path.clone());
        let saved_state = PersistedSessionsState {
            sessions: vec![
                PersistedSession {
                    host_id: mini.clone(),
                    title: "Saved First".into(),
                    working_directory: Some("/workspace/a".into()),
                    linked_ticket_id: None,
                    buddy_species: None,
                    buddy_icon: None,
                    custom_buddy_id: None,
                    buddy_note: None,
                    active: false,
                    tmux_pane_id: Some("%1".into()),
                    folder_id: None,
                    agent_profile: None,
                },
                PersistedSession {
                    host_id: mini.clone(),
                    title: "Saved Second".into(),
                    working_directory: Some("/workspace/b".into()),
                    linked_ticket_id: None,
                    buddy_species: None,
                    buddy_icon: None,
                    custom_buddy_id: None,
                    buddy_note: None,
                    active: true,
                    tmux_pane_id: Some("%2".into()),
                    folder_id: None,
                    agent_profile: None,
                },
            ],
            folders: Vec::new(),
            sidebar_mode: SidebarMode::Expanded,
            dismissed_remote_panes: BTreeMap::from([(
                mini.clone(),
                BTreeSet::from(["%9".to_string()]),
            )]),
        };
        save_sessions_state_atomic(&temp_path, &saved_state)
            .map_err(|err| CoreError::backend("save roster sessions", err.to_string()))?;

        let builtin_agents = AgentRegistry::builtin();
        let mut restored = restore_startup_sessions(
            &mut runtime,
            &mut buddies,
            load_startup_sessions_state(Some(&temp_path)),
            StartupRestoreOptions {
                home_dir: Some("/tmp"),
                default_sidebar_mode: SidebarMode::Expanded,
                agents: &builtin_agents,
                dangerously_skip_permissions: false,
            },
            &mut last_error,
        );
        assert_eq!(last_error, None);
        assert!(runtime.controller().sessions().is_empty());

        send_test_wire(&wire_tx, "%begin 100 1 0\n%end 100 1 0\n")?;
        let cmd1 = cmd_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("recv pause-after", err.to_string()))?;
        assert!(cmd1.starts_with("refresh-client -f pause-after="));
        send_test_wire(&wire_tx, "%begin 100 2 1\n%end 100 2 1\n")?;

        let cmd2 = cmd_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("recv list-panes", err.to_string()))?;
        assert!(cmd2.starts_with("list-panes -s -F "));
        send_test_wire(
            &wire_tx,
            concat!(
                "%begin 100 3 1\n",
                "$0\tAI-Welcome-Kit\t@0\tworker-a\t%10\t/workspace/kit\t0\t\t\t1001\tzsh\n",
                "$0\towo-mux\t@1\tsecond\t%2\t/workspace/b\t0\t\t\t1002\tclaude\n",
                "$0\tAI-Welcome-Kit\t@2\tdismissed\t%9\t/workspace/kit\t0\t\t\t1003\tzsh\n",
                "$0\towo-mux\t@3\tfirst\t%1\t/workspace/a\t0\t\t\t1004\tclaude\n",
                "%end 100 3 1\n",
            ),
        )?;

        let deadline = Instant::now() + Duration::from_secs(2);
        while !runtime
            .session_backend()
            .synced_tmux_host_ids()
            .contains(&mini)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            runtime
                .session_backend()
                .synced_tmux_host_ids()
                .contains(&mini)
        );

        let mut pruned_hosts = HashSet::new();
        let mut unadopted = Vec::new();
        let outcome = reconcile_discovered_panes_into_runtime(
            &mut runtime,
            &mut buddies.controller,
            &mut restored.pending_remote_sessions,
            &mut restored.live_saved_session_slots,
            false,
            false,
            &mut pruned_hosts,
            &mut restored.saved_remote_roster_hosts,
            &mut restored.dismissed_remote_panes,
            &mut unadopted,
            &mut restored.startup_fallback_shell_pending,
            &mut restored.next_session_label_number,
        );
        assert!(outcome.first_error.is_none());
        assert!(outcome.adopted_any);
        assert!(!outcome.spawned_fallback_shell);
        assert!(!restored.startup_fallback_shell_pending);

        let titles: Vec<&str> = runtime
            .controller()
            .sessions()
            .iter()
            .map(|session| session.title.as_str())
            .collect();
        assert_eq!(titles, vec!["Saved First", "Saved Second"]);

        let unadopted_ids: BTreeSet<&str> = unadopted
            .iter()
            .map(|pane| pane.pane.pane_id.as_str())
            .collect();
        assert_eq!(unadopted_ids, BTreeSet::from(["%9", "%10"]));

        let second_id = runtime.controller().sessions()[1].id;
        let closed_info = runtime.session_backend().session_pane_info(second_id);
        assert_eq!(
            closed_info
                .as_ref()
                .map(|(pane, adopted)| (pane.pane.pane_id.as_str(), *adopted)),
            Some(("%2", true))
        );
        runtime.close_session(second_id)?;
        let local_host_id = runtime.local_host_id().clone();
        record_closed_remote_pane(
            &local_host_id,
            closed_info,
            &mut restored.dismissed_remote_panes,
            &mut restored.saved_remote_roster_hosts,
            &mut unadopted,
        );
        assert!(owo_mux_core::is_remote_pane_dismissed(
            &restored.dismissed_remote_panes,
            &mini,
            "%2"
        ));
        assert!(unadopted.iter().any(|pane| pane.pane.pane_id == "%2"));

        while let Ok(cmd) = cmd_rx.recv_timeout(Duration::from_millis(80)) {
            assert!(
                !cmd.starts_with("kill-pane"),
                "closing adopted remote pane must never send kill-pane, got: {cmd}"
            );
        }

        let reattached_id = attach_unadopted_remote_pane_in_runtime(
            &mut runtime,
            &mut unadopted,
            &mut restored.dismissed_remote_panes,
            &mini,
            "%2",
        )?;
        assert_eq!(
            runtime
                .session_backend()
                .session_tmux_pane_id(reattached_id)
                .as_deref(),
            Some("%2")
        );
        assert!(!owo_mux_core::is_remote_pane_dismissed(
            &restored.dismissed_remote_panes,
            &mini,
            "%2"
        ));
        assert!(!unadopted.iter().any(|pane| pane.pane.pane_id == "%2"));

        let unadopted_before_err = unadopted.clone();
        let dismissed_before_err = restored.dismissed_remote_panes.clone();
        let sessions_before_err = runtime.controller().sessions().len();
        let missing_err = attach_unadopted_remote_pane_in_runtime(
            &mut runtime,
            &mut unadopted,
            &mut restored.dismissed_remote_panes,
            &mini,
            "%999",
        );
        assert!(matches!(missing_err, Err(CoreError::BackendFailure { .. })));
        assert_eq!(unadopted, unadopted_before_err);
        assert_eq!(restored.dismissed_remote_panes, dismissed_before_err);
        assert_eq!(runtime.controller().sessions().len(), sessions_before_err);
        Ok(())
    }

    #[test]
    fn reconcile_spawns_fallback_local_shell_when_remote_host_syncs_with_zero_sessions()
    -> Result<(), CoreError> {
        let (transport, wire_tx, cmd_rx) = OneShotTestTransport::pair();
        let mbp = HostId::new("local");
        let mini = HostId::new("devbox");
        let remote_cfg = owo_mux_core::RemoteHostConfig::new(mini.clone(), "Dev Box", "devbox")
            .map_err(CoreError::from)?;
        let remote_tmux = RemoteTmuxSessionBackend::with_transport(
            remote_cfg.clone(),
            transport,
            Duration::from_secs(30),
            Duration::from_secs(30),
        )?;
        let mut multi = MultiHostSessionBackend::new(
            mbp.clone(),
            crate::local_pty::LocalPtySessionBackend::new(),
        );
        multi.add_remote_host(mini.clone(), remote_tmux);

        let size = TerminalSize::new(80, 24, 8, 16)?;
        let mut runtime = CockpitRuntime::new(
            Host::local(mbp.clone(), "MacBook Pro"),
            AppSessionBackend::live(multi),
            size,
            AppTerminalBackend::new_live,
        );
        runtime.register_host(remote_cfg.to_host())?;
        let mut buddies = BuddiesSliverState::new();
        let mut last_error = None;

        let builtin_agents = AgentRegistry::builtin();
        let mut restored = restore_startup_sessions(
            &mut runtime,
            &mut buddies,
            None,
            StartupRestoreOptions {
                home_dir: Some("/tmp"),
                default_sidebar_mode: SidebarMode::Expanded,
                agents: &builtin_agents,
                dangerously_skip_permissions: false,
            },
            &mut last_error,
        );
        assert_eq!(last_error, None);
        assert!(runtime.controller().sessions().is_empty());
        assert!(restored.startup_fallback_shell_pending);

        send_test_wire(&wire_tx, "%begin 100 1 0\n%end 100 1 0\n")?;
        let _ = cmd_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("recv pause", err.to_string()))?;
        send_test_wire(&wire_tx, "%begin 100 2 1\n%end 100 2 1\n")?;
        let _ = cmd_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|err| CoreError::backend("recv list", err.to_string()))?;
        send_test_wire(&wire_tx, "%begin 100 3 1\n%end 100 3 1\n")?;

        let deadline = Instant::now() + Duration::from_secs(2);
        while !runtime
            .session_backend()
            .synced_tmux_host_ids()
            .contains(&mini)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }

        let mut pruned_hosts = HashSet::new();
        let mut unadopted = Vec::new();
        let outcome = reconcile_discovered_panes_into_runtime(
            &mut runtime,
            &mut buddies.controller,
            &mut restored.pending_remote_sessions,
            &mut restored.live_saved_session_slots,
            false,
            false,
            &mut pruned_hosts,
            &mut restored.saved_remote_roster_hosts,
            &mut restored.dismissed_remote_panes,
            &mut unadopted,
            &mut restored.startup_fallback_shell_pending,
            &mut restored.next_session_label_number,
        );
        assert!(outcome.first_error.is_none());
        assert!(outcome.spawned_fallback_shell);
        assert!(!restored.startup_fallback_shell_pending);
        assert_eq!(runtime.controller().sessions().len(), 1);
        assert_eq!(runtime.controller().sessions()[0].host_id, mbp);
        Ok(())
    }

    #[test]
    fn copy_visible_screen_shortcut_matches_only_cmd_shift_c() {
        let cmd_shift = key_modifiers(true, false, false, true);
        assert!(is_copy_visible_screen_shortcut("c", cmd_shift));
        assert!(is_copy_visible_screen_shortcut("C", cmd_shift));

        assert!(!is_copy_visible_screen_shortcut(
            "c",
            key_modifiers(true, false, false, false)
        ));
        assert!(!is_copy_visible_screen_shortcut(
            "c",
            key_modifiers(true, true, false, true)
        ));
        assert!(!is_copy_visible_screen_shortcut(
            "c",
            key_modifiers(true, false, true, true)
        ));
        assert!(!is_copy_visible_screen_shortcut(
            "c",
            key_modifiers(false, true, false, true)
        ));
        assert!(!is_copy_visible_screen_shortcut("v", cmd_shift));
    }

    #[test]
    fn cmd_click_open_url_gesture_requires_plain_cmd_click() {
        let cmd_only = key_modifiers(true, false, false, false);
        assert!(is_cmd_link_modifier_active(cmd_only));
        assert!(!is_cmd_link_modifier_active(key_modifiers(
            false, false, false, false
        )));
        assert!(!is_cmd_link_modifier_active(key_modifiers(
            true, false, false, true
        )));
        assert!(!is_cmd_link_modifier_active(key_modifiers(
            true, false, true, false
        )));
        assert!(!is_cmd_link_modifier_active(key_modifiers(
            true, true, false, false
        )));

        assert!(!is_cmd_click_open_url_gesture(0, cmd_only));
        assert!(is_cmd_click_open_url_gesture(1, cmd_only));
        assert!(is_cmd_click_open_url_gesture(2, cmd_only));
        assert!(!is_cmd_click_open_url_gesture(
            1,
            key_modifiers(false, false, false, false)
        ));
        assert!(!is_cmd_click_open_url_gesture(
            1,
            key_modifiers(true, false, false, true)
        ));
        assert!(!is_cmd_click_open_url_gesture(
            1,
            key_modifiers(true, false, true, false)
        ));
        assert!(!is_cmd_click_open_url_gesture(
            1,
            key_modifiers(true, true, false, false)
        ));
    }

    #[test]
    fn refresh_all_shortcut_binds_cmd_r_and_cmd_shift_r_anywhere_without_ctrl_or_alt() {
        let cmd_only = key_modifiers(true, false, false, false);
        let cmd_shift = key_modifiers(true, false, false, true);
        let ctrl_only = key_modifiers(false, true, false, false);
        let cmd_ctrl = key_modifiers(true, true, false, false);
        let cmd_alt = key_modifiers(true, false, true, false);
        let cmd_alt_shift = key_modifiers(true, false, true, true);
        let plain = key_modifiers(false, false, false, false);

        assert!(is_refresh_all_shortcut("r", cmd_only));
        assert!(is_refresh_all_shortcut("R", cmd_only));
        assert!(is_refresh_all_shortcut("r", cmd_shift));
        assert!(is_refresh_all_shortcut("R", cmd_shift));

        assert!(!is_refresh_all_shortcut("r", plain));
        assert!(!is_refresh_all_shortcut("r", ctrl_only));
        assert!(!is_refresh_all_shortcut("r", cmd_ctrl));
        assert!(!is_refresh_all_shortcut("r", cmd_alt));
        assert!(!is_refresh_all_shortcut("r", cmd_alt_shift));
        assert!(!is_refresh_all_shortcut("t", cmd_only));
        assert!(!is_refresh_all_shortcut("t", cmd_shift));
    }

    #[test]
    fn terminal_zoom_shortcuts_match_cmd_plus_minus_zero_and_preserve_cmd_shift_zero() {
        let cmd_only = key_modifiers(true, false, false, false);
        let cmd_shift = key_modifiers(true, false, false, true);
        let cmd_ctrl = key_modifiers(true, true, false, false);
        let cmd_alt = key_modifiers(true, false, true, false);
        let ctrl_only = key_modifiers(false, true, false, false);
        let plain = key_modifiers(false, false, false, false);

        assert_eq!(
            resolve_terminal_zoom_shortcut("=", cmd_only),
            Some(TerminalZoomShortcut::ZoomIn)
        );
        assert_eq!(
            resolve_terminal_zoom_shortcut("+", cmd_only),
            Some(TerminalZoomShortcut::ZoomIn)
        );
        assert_eq!(
            resolve_terminal_zoom_shortcut("=", cmd_shift),
            Some(TerminalZoomShortcut::ZoomIn)
        );
        assert_eq!(
            resolve_terminal_zoom_shortcut("+", cmd_shift),
            Some(TerminalZoomShortcut::ZoomIn)
        );
        assert_eq!(
            resolve_terminal_zoom_shortcut("NumpadAdd", cmd_only),
            Some(TerminalZoomShortcut::ZoomIn)
        );

        assert_eq!(
            resolve_terminal_zoom_shortcut("-", cmd_only),
            Some(TerminalZoomShortcut::ZoomOut)
        );
        assert_eq!(
            resolve_terminal_zoom_shortcut("NumpadSubtract", cmd_only),
            Some(TerminalZoomShortcut::ZoomOut)
        );
        assert_eq!(resolve_terminal_zoom_shortcut("-", cmd_shift), None);

        assert_eq!(
            resolve_terminal_zoom_shortcut("0", cmd_only),
            Some(TerminalZoomShortcut::Reset)
        );
        assert_eq!(
            resolve_terminal_zoom_shortcut("Numpad0", cmd_only),
            Some(TerminalZoomShortcut::Reset)
        );
        assert_eq!(resolve_terminal_zoom_shortcut("0", cmd_shift), None);

        assert_eq!(resolve_terminal_zoom_shortcut("=", plain), None);
        assert_eq!(resolve_terminal_zoom_shortcut("=", ctrl_only), None);
        assert_eq!(resolve_terminal_zoom_shortcut("=", cmd_ctrl), None);
        assert_eq!(resolve_terminal_zoom_shortcut("=", cmd_alt), None);
        assert_eq!(resolve_terminal_zoom_shortcut("-", cmd_alt), None);
        assert_eq!(resolve_terminal_zoom_shortcut("0", cmd_ctrl), None);
    }

    #[test]
    fn compute_next_shell_deadline_ms_selects_earliest_due_or_idle_heartbeat_ceiling() {
        assert_eq!(
            compute_next_shell_deadline_ms(1_000, None, None, None, None, None, None, None),
            1_000 + UI_HEARTBEAT_IDLE_INTERVAL_MS
        );
        assert_eq!(
            compute_next_shell_deadline_ms(
                1_000,
                Some(1_125),
                Some(1_041),
                Some(4_500),
                Some(2_000),
                Some(3_000),
                Some(1_250),
                Some(7_000),
            ),
            1_041
        );
        assert_eq!(
            compute_next_shell_deadline_ms(
                1_000,
                Some(1_125),
                None,
                Some(4_500),
                Some(2_000),
                Some(3_000),
                Some(1_250),
                None,
            ),
            1_125
        );
        assert_eq!(
            compute_next_shell_deadline_ms(
                1_000,
                None,
                None,
                Some(1_500),
                Some(1_800),
                None,
                Some(1_250),
                Some(1_100),
            ),
            1_100
        );
        assert_eq!(
            compute_next_shell_deadline_ms(
                1_000,
                None,
                None,
                Some(9_000),
                None,
                Some(5_000),
                None,
                None,
            ),
            1_000 + UI_HEARTBEAT_IDLE_INTERVAL_MS
        );
    }

    #[test]
    fn plain_command_shortcuts_retire_cmd_digits_and_cmd_shift_u_while_preserving_active_bindings()
    {
        let cmd_only = key_modifiers(true, false, false, false);
        let cmd_shift = key_modifiers(true, false, false, true);

        for digit in ["1", "2", "3", "4", "5", "6", "7", "8", "9"] {
            assert_eq!(
                resolve_plain_command_shortcut(digit, cmd_only),
                None,
                "expected Cmd+{digit} shortcut to be retired"
            );
        }
        assert_eq!(resolve_plain_command_shortcut("u", cmd_shift), None);
        assert_eq!(resolve_plain_command_shortcut("U", cmd_shift), None);
        assert_eq!(resolve_plain_command_shortcut("u", cmd_only), None);

        assert_eq!(
            resolve_plain_command_shortcut("n", cmd_only),
            Some(PlainCommandShortcut::NewSession)
        );
        assert_eq!(
            resolve_plain_command_shortcut("s", cmd_only),
            Some(PlainCommandShortcut::ToggleSystemMonitor)
        );
        assert_eq!(
            resolve_plain_command_shortcut("S", cmd_only),
            Some(PlainCommandShortcut::ToggleSystemMonitor)
        );
        assert_eq!(resolve_plain_command_shortcut("s", cmd_shift), None);
        assert_eq!(
            resolve_plain_command_shortcut("s", key_modifiers(false, false, false, false)),
            None
        );

        assert!(is_toggle_session_tracker_shortcut("s", cmd_shift));
        assert!(is_toggle_session_tracker_shortcut("S", cmd_shift));
        assert!(!is_toggle_session_tracker_shortcut("s", cmd_only));
        assert!(!is_toggle_session_tracker_shortcut(
            "s",
            key_modifiers(true, true, false, true)
        ));
        assert!(!is_toggle_session_tracker_shortcut(
            "s",
            key_modifiers(true, false, true, true)
        ));
        assert!(!is_toggle_session_tracker_shortcut(
            "s",
            key_modifiers(false, false, false, true)
        ));
        assert!(!is_toggle_session_tracker_shortcut("m", cmd_shift));

        let plain = key_modifiers(false, false, false, false);
        let shift_only = key_modifiers(false, false, false, true);
        assert_eq!(
            resolve_system_monitor_key_action("s", cmd_only),
            SystemMonitorKeyAction::Close
        );
        assert_eq!(
            resolve_system_monitor_key_action("S", cmd_only),
            SystemMonitorKeyAction::Close
        );
        assert_eq!(
            resolve_system_monitor_key_action("escape", plain),
            SystemMonitorKeyAction::Close
        );
        assert_eq!(
            resolve_system_monitor_key_action("r", cmd_only),
            SystemMonitorKeyAction::RefreshAll
        );
        assert_eq!(
            resolve_system_monitor_key_action("R", cmd_shift),
            SystemMonitorKeyAction::RefreshAll
        );
        assert_eq!(
            resolve_system_monitor_key_action("m", cmd_shift),
            SystemMonitorKeyAction::Consume
        );
        assert_eq!(
            resolve_system_monitor_key_action("s", cmd_shift),
            SystemMonitorKeyAction::Consume
        );
        assert_eq!(
            resolve_system_monitor_key_action("q", cmd_only),
            SystemMonitorKeyAction::PassThroughQuit
        );
        assert_eq!(
            resolve_system_monitor_key_action("right", plain),
            SystemMonitorKeyAction::NextHost
        );
        assert_eq!(
            resolve_system_monitor_key_action("tab", plain),
            SystemMonitorKeyAction::NextHost
        );
        assert_eq!(
            resolve_system_monitor_key_action("left", plain),
            SystemMonitorKeyAction::PrevHost
        );
        assert_eq!(
            resolve_system_monitor_key_action("tab", shift_only),
            SystemMonitorKeyAction::PrevHost
        );

        assert_eq!(
            resolve_toast_bottom_inset_px(true, false),
            STATUS_BAR_HEIGHT_PX
        );
        assert_eq!(resolve_toast_bottom_inset_px(true, true), 0.0);
        assert_eq!(resolve_toast_bottom_inset_px(false, false), 0.0);
        assert_eq!(resolve_toast_bottom_inset_px(false, true), 0.0);
        assert_eq!(sidebar_breathing_next_deadline_ms(1_000, false, false), None);
        assert_eq!(
            sidebar_breathing_next_deadline_ms(1_000, true, false),
            Some(1_000 + crate::theme::BREATHING_FRAME_INTERVAL_MS)
        );
        assert_eq!(
            sidebar_breathing_next_deadline_ms(1_000, false, true),
            Some(1_000 + crate::theme::BREATHING_FRAME_INTERVAL_MS)
        );
        assert_eq!(
            sidebar_breathing_next_deadline_ms(u64::MAX, true, true),
            Some(u64::MAX)
        );
        assert_eq!(
            copy_text_for_history_target(Some("  /workspace/Office  "), "Fallback"),
            "/workspace/Office"
        );
        assert_eq!(
            copy_text_for_history_target(Some("   "), "Fallback Title"),
            "Fallback Title"
        );
        assert_eq!(
            copy_text_for_history_target(None, "Fallback Title"),
            "Fallback Title"
        );
        assert_eq!(
            resolve_plain_command_shortcut("w", cmd_only),
            Some(PlainCommandShortcut::CloseSession)
        );
        assert_eq!(
            resolve_plain_command_shortcut("b", cmd_only),
            Some(PlainCommandShortcut::CyclePanelLayout)
        );
        assert_eq!(
            resolve_plain_command_shortcut("B", cmd_only),
            Some(PlainCommandShortcut::CyclePanelLayout)
        );
        assert_eq!(resolve_plain_command_shortcut("b", cmd_shift), None);
        assert_eq!(
            resolve_plain_command_shortcut("m", cmd_only),
            Some(PlainCommandShortcut::ToggleTicketsKanban)
        );
        assert_eq!(
            resolve_plain_command_shortcut("M", cmd_only),
            Some(PlainCommandShortcut::ToggleTicketsKanban)
        );
        assert_eq!(resolve_plain_command_shortcut("m", cmd_shift), None);
        assert_eq!(
            resolve_plain_command_shortcut("a", cmd_only),
            Some(PlainCommandShortcut::SelectAll)
        );
        assert_eq!(
            resolve_plain_command_shortcut("c", cmd_only),
            Some(PlainCommandShortcut::Copy)
        );
        assert_eq!(
            resolve_plain_command_shortcut("x", cmd_only),
            Some(PlainCommandShortcut::Cut)
        );
        assert_eq!(
            resolve_plain_command_shortcut("v", cmd_only),
            Some(PlainCommandShortcut::Paste)
        );

        assert!(is_selection_delete_key(&TerminalKeyInput {
            key: "backspace".into(),
            key_char: None,
            modifiers: key_modifiers(false, false, false, false),
        }));
        assert!(is_selection_delete_key(&TerminalKeyInput {
            key: "delete".into(),
            key_char: None,
            modifiers: key_modifiers(false, false, false, false),
        }));
        for (key, mods) in [
            ("backspace", key_modifiers(true, false, false, false)),
            ("backspace", key_modifiers(false, true, false, false)),
            ("backspace", key_modifiers(false, false, true, false)),
            ("backspace", key_modifiers(false, false, false, true)),
            ("delete", key_modifiers(true, false, false, false)),
            ("delete", key_modifiers(false, false, false, true)),
            ("a", key_modifiers(false, false, false, false)),
            ("x", key_modifiers(true, false, false, false)),
        ] {
            assert!(
                !is_selection_delete_key(&TerminalKeyInput {
                    key: key.into(),
                    key_char: None,
                    modifiers: mods,
                }),
                "unexpected selection-delete trigger for {key} {mods:?}"
            );
        }

        assert_eq!(
            resolve_plain_command_shortcut("n", key_modifiers(true, true, false, false)),
            None
        );
        assert_eq!(
            resolve_plain_command_shortcut("n", key_modifiers(true, false, true, false)),
            None
        );
        assert_eq!(
            resolve_plain_command_shortcut("n", key_modifiers(true, false, false, true)),
            None
        );
        assert_eq!(
            resolve_plain_command_shortcut("n", key_modifiers(false, false, false, false)),
            None
        );
    }

    #[test]
    fn build_file_palette_items_projects_host_metadata_and_root_paths() {
        let target = FileIndexTarget {
            host_id: HostId::new("devbox"),
            root_dir: "/workspace/owo-mux".into(),
            remote_ssh: Some(RemoteFileIndexTarget {
                ssh_alias: "devbox".into(),
                host_config: None,
            }),
        };
        let index = WorkspaceFileIndex {
            files: vec!["crates/owo-mux-core/src/palette.rs".into()],
            truncated: false,
        };
        assert_eq!(format_workspace_target_label(&target), "devbox · owo-mux");

        let items = build_file_palette_items(&target, &index);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].category, PaletteCategory::File);
        assert_eq!(items[0].title, "crates/owo-mux-core/src/palette.rs");
        assert_eq!(items[0].subtitle, "devbox · owo-mux");
        assert_eq!(
            items[0].kind,
            PaletteItemKind::File {
                host_id: HostId::new("devbox"),
                root_dir: "/workspace/owo-mux".into(),
                relative_path: "crates/owo-mux-core/src/palette.rs".into(),
                is_remote: true,
            }
        );
    }

    #[test]
    fn modal_occlusion_hides_both_ambient_and_artifact_hosts_without_losing_state()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut ambient = AmbientSliverHost::new(AmbientSliverState::default(), true);
        let mut artifact = ArtifactPanelHost::new();
        artifact.set_visible(true);
        ambient.set_visible(true)?;
        assert!(ambient.should_animate_now());

        ambient.set_occluded(true);
        artifact.set_visible(false);
        assert!(ambient.is_occluded());
        assert!(ambient.is_visible());
        assert!(!ambient.should_animate_now());
        assert!(!artifact.is_visible());

        ambient.set_occluded(false);
        artifact.set_visible(true);
        assert!(!ambient.is_occluded());
        assert!(ambient.is_visible());
        assert!(ambient.should_animate_now());
        assert!(artifact.is_visible());
        Ok(())
    }

    #[test]
    fn artifact_hover_preview_occlusion_gate_blocks_modals_picker_blur_and_hidden_tab() {
        assert!(should_allow_artifact_hover_preview(
            true, false, false, true
        ));
        assert!(!should_allow_artifact_hover_preview(
            false, false, false, true
        ));
        assert!(!should_allow_artifact_hover_preview(
            true, true, false, true
        ));
        assert!(!should_allow_artifact_hover_preview(
            true, false, true, true
        ));
        assert!(!should_allow_artifact_hover_preview(
            true, false, false, false
        ));
    }

    #[test]
    fn ambient_picker_key_handler_dismisses_on_escape_blocks_pty_typing_and_passes_cmd_shortcuts() {
        let plain = key_modifiers(false, false, false, false);
        let cmd_only = key_modifiers(true, false, false, false);
        let cmd_shift = key_modifiers(true, false, false, true);
        let shift_only = key_modifiers(false, false, false, true);

        assert_eq!(
            route_floating_picker_key(true, "escape", plain),
            BuddyPickerKeyOutcome::Dismissed
        );
        assert_eq!(
            route_floating_picker_key(false, "escape", plain),
            BuddyPickerKeyOutcome::PassThrough
        );
        assert_eq!(
            route_floating_picker_key(true, "escape", cmd_only),
            BuddyPickerKeyOutcome::PassThrough
        );
        assert_eq!(
            route_floating_picker_key(true, "v", cmd_shift),
            BuddyPickerKeyOutcome::PassThrough
        );
        assert_eq!(
            route_floating_picker_key(true, "escape", shift_only),
            BuddyPickerKeyOutcome::Consumed
        );
        assert_eq!(
            route_floating_picker_key(true, "backspace", plain),
            BuddyPickerKeyOutcome::Consumed
        );
        assert_eq!(
            route_floating_picker_key(true, "a", plain),
            BuddyPickerKeyOutcome::Consumed
        );
    }

    #[test]
    fn condensed_sessions_rail_mode_transitions_overlays_and_persistence_round_trip()
    -> Result<(), CoreError> {
        let mut runtime = build_sim_runtime()?;
        let s1 = runtime.spawn_local_session("one".into(), None)?;
        let mut sidebar_mode = SidebarMode::Expanded;

        let condensed_target = sidebar_mode.toggle_condensed();
        assert!(apply_sidebar_mode_transition(
            &mut runtime,
            &mut sidebar_mode,
            condensed_target,
        )?);
        assert_eq!(sidebar_mode, SidebarMode::Condensed);
        assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));
        assert_eq!(
            crate::theme::sidebar_width_px(sidebar_mode),
            crate::theme::SIDEBAR_CONDENSED_WIDTH_PX
        );

        let mut sidebar_rename = Some(InlineSidebarRename::for_session(s1, "one"));
        let mut sidebar_context_menu = Some((
            SidebarContextMenuTarget::Session(s1),
            Point::new(px(24.0), px(48.0)),
        ));
        dismiss_sidebar_overlays_for_mode(
            SidebarMode::Condensed,
            &mut sidebar_rename,
            &mut sidebar_context_menu,
        );
        assert!(sidebar_rename.is_none());
        assert!(sidebar_context_menu.is_none());

        assert!(!apply_sidebar_mode_transition(
            &mut runtime,
            &mut sidebar_mode,
            SidebarMode::Condensed,
        )?);
        assert_eq!(sidebar_mode, SidebarMode::Condensed);

        let expanded_target = sidebar_mode.toggle_condensed();
        assert!(apply_sidebar_mode_transition(
            &mut runtime,
            &mut sidebar_mode,
            expanded_target,
        )?);
        assert_eq!(sidebar_mode, SidebarMode::Expanded);
        assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));
        assert_eq!(
            crate::theme::sidebar_width_px(sidebar_mode),
            crate::theme::SIDEBAR_WIDTH_PX
        );

        let mut expanded_rename = Some(InlineSidebarRename::for_session(s1, "one"));
        let mut expanded_context_menu = Some((
            SidebarContextMenuTarget::Session(s1),
            Point::new(px(30.0), px(72.0)),
        ));
        dismiss_sidebar_overlays_for_mode(
            SidebarMode::Expanded,
            &mut expanded_rename,
            &mut expanded_context_menu,
        );
        assert!(expanded_rename.is_some());
        assert!(expanded_context_menu.is_none());

        assert!(!apply_sidebar_mode_transition(
            &mut runtime,
            &mut sidebar_mode,
            SidebarMode::Expanded,
        )?);

        assert_eq!(
            sidebar_mode_for_layout_preset(LayoutPreset::Focus),
            SidebarMode::Condensed
        );
        assert_eq!(
            sidebar_mode_for_layout_preset(LayoutPreset::Default),
            SidebarMode::Expanded
        );
        assert_eq!(
            sidebar_mode_for_layout_preset(LayoutPreset::Review),
            SidebarMode::Expanded
        );

        assert!(apply_sidebar_mode_transition(
            &mut runtime,
            &mut sidebar_mode,
            sidebar_mode_for_layout_preset(LayoutPreset::Focus),
        )?);
        assert_eq!(sidebar_mode, SidebarMode::Condensed);

        apply_default_layout_reset(&mut runtime, &mut sidebar_mode)
            .map_err(|err| CoreError::backend("reset layout from condensed", err.to_string()))?;
        assert_eq!(sidebar_mode, SidebarMode::Expanded);
        assert!(runtime.controller().is_panel_visible(PanelSlot::Sidebar));

        let buddies = owo_mux_core::BuddyStateController::new();
        let persisted =
            owo_mux_core::capture_persisted_sessions(runtime.controller(), &buddies, &[], |_| None)
                .with_sidebar_mode(SidebarMode::Condensed);
        let encoded = owo_mux_core::serialize_sessions_state(&persisted);
        let decoded = owo_mux_core::parse_sessions_state(&encoded)
            .map_err(|err| CoreError::backend("parse sessions", err.to_string()))?;
        assert_eq!(decoded.sidebar_mode, SidebarMode::Condensed);

        Ok(())
    }

    #[test]
    fn startup_keep_alive_enables_by_default_releases_on_drop_and_surfaces_fault_without_panic()
    -> Result<(), CoreError> {
        let sim = owo_mux_core::SimPowerAssertion::new(owo_mux_core::PowerEnvironment::default());
        {
            let mut keep_alive = KeepAliveController::new(sim.clone());
            assert!(!keep_alive.is_enabled());
            assert_eq!(enable_startup_keep_alive(&mut keep_alive), None);
            assert!(keep_alive.is_enabled());
            assert_eq!(sim.active_handle_count()?, 1);
            assert_eq!(sim.acquire_count()?, 1);
        }
        assert_eq!(sim.active_handle_count()?, 0);
        assert_eq!(sim.release_count()?, 1);

        let mut shutdown_keep_alive = KeepAliveController::new(sim.clone());
        assert_eq!(enable_startup_keep_alive(&mut shutdown_keep_alive), None);
        assert_eq!(sim.active_handle_count()?, 1);
        assert!(!shutdown_keep_alive.disable()?.enabled);
        assert!(!shutdown_keep_alive.disable()?.enabled);
        assert_eq!(sim.active_handle_count()?, 0);
        assert_eq!(sim.release_count()?, 2);

        let failing_sim =
            owo_mux_core::SimPowerAssertion::new(owo_mux_core::PowerEnvironment::default());
        failing_sim.fail_next_acquire("IOKit assertion unavailable")?;
        let mut failing_keep_alive = KeepAliveController::new(failing_sim.clone());
        let err = enable_startup_keep_alive(&mut failing_keep_alive);
        assert_eq!(
            err.as_deref(),
            Some("acquire_idle_sleep_assertion: IOKit assertion unavailable")
        );
        assert!(!failing_keep_alive.is_enabled());
        assert_eq!(failing_sim.active_handle_count()?, 0);
        Ok(())
    }

    #[test]
    fn cycle_panel_layout_walks_all_four_states_and_returns_to_both_open() {
        let state_0 = (SidebarMode::Expanded, true);
        let state_1 = cycle_panel_layout(state_0.0, state_0.1);
        assert_eq!(state_1, (SidebarMode::Expanded, false));

        let state_2 = cycle_panel_layout(state_1.0, state_1.1);
        assert_eq!(state_2, (SidebarMode::Condensed, true));

        let state_3 = cycle_panel_layout(state_2.0, state_2.1);
        assert_eq!(state_3, (SidebarMode::Condensed, false));

        let state_4 = cycle_panel_layout(state_3.0, state_3.1);
        assert_eq!(state_4, state_0);
    }

    #[test]
    fn cycle_panel_layout_reopens_right_drawer_on_last_active_tab() -> Result<(), CoreError> {
        let mut runtime = build_sim_runtime()?;
        runtime.select_right_drawer_tab(RightDrawerTab::Artifact)?;
        let mut sidebar_mode = SidebarMode::Expanded;

        let expected = [
            (SidebarMode::Expanded, None),
            (SidebarMode::Condensed, Some(RightDrawerTab::Artifact)),
            (SidebarMode::Condensed, None),
            (SidebarMode::Expanded, Some(RightDrawerTab::Artifact)),
        ];

        for (expected_mode, expected_tab) in expected {
            let currently_open = runtime.controller().active_right_drawer_tab().is_some();
            let (next_mode, next_open) = cycle_panel_layout(sidebar_mode, currently_open);
            if next_mode != sidebar_mode {
                apply_sidebar_mode_transition(&mut runtime, &mut sidebar_mode, next_mode)?;
            }
            if currently_open != next_open {
                runtime.toggle_right_drawer()?;
            }
            assert_eq!(sidebar_mode, expected_mode);
            assert_eq!(runtime.controller().active_right_drawer_tab(), expected_tab);
        }
        Ok(())
    }

    #[test]
    fn toggle_tickets_kanban_shortcut_matches_cmd_m_and_cmd_shift_k_only() {
        let cmd_shift = key_modifiers(true, false, false, true);
        let cmd_only = key_modifiers(true, false, false, false);
        assert!(is_toggle_tickets_kanban_shortcut("m", cmd_only));
        assert!(is_toggle_tickets_kanban_shortcut("M", cmd_only));
        assert!(is_toggle_tickets_kanban_shortcut("k", cmd_shift));
        assert!(is_toggle_tickets_kanban_shortcut("K", cmd_shift));

        assert!(!is_toggle_tickets_kanban_shortcut("b", cmd_only));
        assert!(!is_toggle_tickets_kanban_shortcut("B", cmd_only));
        assert!(!is_toggle_tickets_kanban_shortcut("m", cmd_shift));
        assert!(!is_toggle_tickets_kanban_shortcut(
            "m",
            key_modifiers(true, true, false, false)
        ));
        assert!(!is_toggle_tickets_kanban_shortcut(
            "m",
            key_modifiers(true, false, true, false)
        ));
        assert!(!is_toggle_tickets_kanban_shortcut(
            "m",
            key_modifiers(false, false, false, false)
        ));
        assert!(!is_toggle_tickets_kanban_shortcut("k", cmd_only));
        assert!(!is_toggle_tickets_kanban_shortcut(
            "k",
            key_modifiers(true, true, false, true)
        ));
        assert!(!is_toggle_tickets_kanban_shortcut(
            "k",
            key_modifiers(true, false, true, true)
        ));
        assert!(!is_toggle_tickets_kanban_shortcut(
            "k",
            key_modifiers(false, false, false, true)
        ));
        assert!(!is_toggle_tickets_kanban_shortcut("t", cmd_shift));
    }

    #[test]
    fn tickets_modal_escape_action_closes_runbook_popover_detail_launcher_then_board() {
        assert_eq!(
            resolve_tickets_modal_escape_action(true, true, true, true),
            TicketsModalEscapeAction::CloseRunbookPopover
        );
        assert_eq!(
            resolve_tickets_modal_escape_action(true, false, false, true),
            TicketsModalEscapeAction::CloseRunbookPopover
        );
        assert_eq!(
            resolve_tickets_modal_escape_action(true, false, false, false),
            TicketsModalEscapeAction::CloseRunbookPopover
        );
        assert_eq!(
            resolve_tickets_modal_escape_action(false, true, true, true),
            TicketsModalEscapeAction::CloseDetail
        );
        assert_eq!(
            resolve_tickets_modal_escape_action(false, true, false, true),
            TicketsModalEscapeAction::CloseDetail
        );
        assert_eq!(
            resolve_tickets_modal_escape_action(false, true, false, false),
            TicketsModalEscapeAction::CloseDetail
        );
        assert_eq!(
            resolve_tickets_modal_escape_action(false, false, true, true),
            TicketsModalEscapeAction::CancelDispatchLauncher
        );
        assert_eq!(
            resolve_tickets_modal_escape_action(false, false, false, true),
            TicketsModalEscapeAction::CloseBoard
        );
        assert_eq!(
            resolve_tickets_modal_escape_action(false, false, true, false),
            TicketsModalEscapeAction::Ignore
        );
        assert_eq!(
            resolve_tickets_modal_escape_action(false, false, false, false),
            TicketsModalEscapeAction::Ignore
        );
    }

    #[test]
    fn kanban_platform_key_passes_through_plain_cmd_q_only() {
        let cmd_only = key_modifiers(true, false, false, false);
        assert!(should_pass_through_kanban_platform_key("q", cmd_only));
        assert!(should_pass_through_kanban_platform_key("Q", cmd_only));

        assert!(!should_pass_through_kanban_platform_key(
            "q",
            key_modifiers(true, false, false, true)
        ));
        assert!(!should_pass_through_kanban_platform_key(
            "q",
            key_modifiers(true, true, false, false)
        ));
        assert!(!should_pass_through_kanban_platform_key(
            "q",
            key_modifiers(false, false, false, false)
        ));
        assert!(!should_pass_through_kanban_platform_key("w", cmd_only));
    }

    #[test]
    fn command_palette_session_meta_omits_needs_input_text_and_keeps_other_statuses() {
        let (attn_sub, attn_kw) = format_command_palette_session_meta(
            "devbox",
            SessionStatus::NeedsAttention,
            Some("/home/devbox/owo-mux"),
        );
        assert_eq!(attn_sub, "devbox · /home/devbox/owo-mux");
        assert!(!attn_sub.to_ascii_lowercase().contains("needs input"));
        assert!(!attn_kw.to_ascii_lowercase().contains("needs input"));

        let (attn_no_cwd, _) =
            format_command_palette_session_meta("local", SessionStatus::NeedsAttention, None);
        assert_eq!(attn_no_cwd, "local");

        let (running_sub, running_kw) = format_command_palette_session_meta(
            "local",
            SessionStatus::Running,
            Some("/workspace/owo-mux"),
        );
        assert_eq!(running_sub, "local · working · /workspace/owo-mux");
        assert_eq!(running_kw, "session local working");

        let (error_sub, error_kw) =
            format_command_palette_session_meta("devbox", SessionStatus::Error, None);
        assert_eq!(error_sub, "devbox · error");
        assert_eq!(error_kw, "session devbox error");
    }

    #[test]
    fn resolve_next_theme_state_preserves_attention_override_and_detects_noops()
    -> Result<(), Box<dyn std::error::Error>> {
        let initial_colors = ThemeColors::from_preset(ThemePreset::Midnight);
        assert_eq!(
            resolve_next_theme_state(
                ThemePreset::Midnight,
                None,
                initial_colors,
                Some(ThemePreset::Midnight),
                None,
                None,
            ),
            None
        );

        let updated = resolve_next_theme_state(
            ThemePreset::Midnight,
            None,
            initial_colors,
            None,
            Some(Some(0x22D3EE)),
            None,
        );
        assert_eq!(
            updated,
            Some(ResolvedThemeTransition {
                preset: ThemePreset::Midnight,
                attention_color: Some(0x22D3EE),
                colors: ThemeColors::resolve(ThemePreset::Midnight, Some(0x22D3EE)),
                settings_changed: true,
            })
        );

        let after_preset_switch = resolve_next_theme_state(
            ThemePreset::Midnight,
            Some(0x22D3EE),
            ThemeColors::resolve(ThemePreset::Midnight, Some(0x22D3EE)),
            Some(ThemePreset::MonochromeLight),
            None,
            None,
        );
        assert_eq!(
            after_preset_switch,
            Some(ResolvedThemeTransition {
                preset: ThemePreset::MonochromeLight,
                attention_color: Some(0x22D3EE),
                colors: ThemeColors::resolve(ThemePreset::MonochromeLight, Some(0x22D3EE)),
                settings_changed: true,
            })
        );

        let parsed_args =
            owo_mux_core::parse_json(r##"{"overrides":{"border_accent":"#123456"}}"##)?;
        let owo_mux_core::ControlCommand::SetTheme { overrides, .. } =
            owo_mux_core::ControlCommand::from_tool_call("set_theme", &parsed_args)?
        else {
            return Err("expected set_theme command".into());
        };
        let overrides_only = resolve_next_theme_state(
            ThemePreset::MonochromeLight,
            Some(0x22D3EE),
            ThemeColors::resolve(ThemePreset::MonochromeLight, Some(0x22D3EE)),
            None,
            None,
            Some(&overrides),
        );
        assert_eq!(
            overrides_only,
            Some(ResolvedThemeTransition {
                preset: ThemePreset::MonochromeLight,
                attention_color: Some(0x22D3EE),
                colors: ThemeColors::resolve(ThemePreset::MonochromeLight, Some(0x22D3EE))
                    .with_overrides(&overrides),
                settings_changed: false,
            })
        );

        let preset_and_overrides = resolve_next_theme_state(
            ThemePreset::MonochromeLight,
            Some(0x22D3EE),
            ThemeColors::resolve(ThemePreset::MonochromeLight, Some(0x22D3EE)),
            Some(ThemePreset::TokyoNight),
            None,
            Some(&overrides),
        );
        assert_eq!(
            preset_and_overrides,
            Some(ResolvedThemeTransition {
                preset: ThemePreset::TokyoNight,
                attention_color: Some(0x22D3EE),
                colors: ThemeColors::resolve(ThemePreset::TokyoNight, Some(0x22D3EE))
                    .with_overrides(&overrides),
                settings_changed: true,
            })
        );

        let reset_default = resolve_next_theme_state(
            ThemePreset::MonochromeLight,
            Some(0x22D3EE),
            ThemeColors::resolve(ThemePreset::MonochromeLight, Some(0x22D3EE)),
            None,
            Some(None),
            None,
        );
        assert_eq!(
            reset_default,
            Some(ResolvedThemeTransition {
                preset: ThemePreset::MonochromeLight,
                attention_color: None,
                colors: ThemeColors::from_preset(ThemePreset::MonochromeLight),
                settings_changed: true,
            })
        );
        Ok(())
    }

    #[test]
    fn apply_icon_pack_to_all_state_clears_pinned_custom_and_pending_overrides_and_preserves_notes()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let s1 = controller.create_session(&HostId::new("local"), "one".into(), None)?;
        let s2 = controller.create_session(&HostId::new("local"), "two".into(), None)?;
        let s3 = controller.create_session(&HostId::new("local"), "three".into(), None)?;

        let mut buddies = owo_mux_core::BuddyStateController::new();
        buddies.set_species_override(s1, owo_mux_core::BuddySpecies::Wisp);
        buddies.set_custom_sprite(s2, 4, 4, vec![255u8; 4 * 4 * 4])?;
        buddies.set_note(s2, Some("keep note".into()))?;
        buddies.set_icon_override(
            s3,
            BuddyIconId::OwOStandard(owo_mux_core::StandardBuddy::Spark),
        );

        let mut app_settings = AppSettings::default();
        let mut picker = Some(BuddyCharacterPickerState {
            session_id: s1,
            anchor_y_px: 120.0,
            selected_pack: IconPackId::OwOStandard,
            custom_tab_selected: false,
            selected_local_pack_id: None,
        });
        let mut pending_remote = vec![(
            0usize,
            PersistedSession {
                host_id: HostId::new("devbox"),
                title: "Remote".into(),
                working_directory: None,
                linked_ticket_id: None,
                buddy_species: Some(owo_mux_core::BuddySpecies::Clack),
                buddy_icon: Some(BuddyIconId::OwOStandard(owo_mux_core::StandardBuddy::Clack)),
                custom_buddy_id: None,
                buddy_note: Some("remote note".into()),
                active: false,
                tmux_pane_id: Some("%4".into()),
                folder_id: None,
                agent_profile: None,
            },
        )];

        assert!(apply_icon_pack_to_all_state(
            &mut buddies,
            &mut app_settings,
            &mut picker,
            &mut pending_remote,
            IconPackId::Agent,
        ));
        assert_eq!(buddies.active_pack(), IconPackId::Agent);
        assert_eq!(app_settings.icon_pack, IconPackId::Agent);
        assert_eq!(
            picker.as_ref().map(|state| state.selected_pack),
            Some(IconPackId::Agent)
        );
        assert!(!buddies.has_any_sprite_overrides());
        assert_eq!(buddies.note_override(s2), Some("keep note"));
        assert_eq!(pending_remote[0].1.buddy_icon, None);
        assert_eq!(pending_remote[0].1.buddy_species, None);
        assert_eq!(
            pending_remote[0].1.buddy_note.as_deref(),
            Some("remote note")
        );

        assert!(apply_icon_pack_to_all_state(
            &mut buddies,
            &mut app_settings,
            &mut picker,
            &mut pending_remote,
            IconPackId::OwOStandard,
        ));
        let projected = buddies.project_buddies(&controller, 0);
        assert_eq!(
            projected[0].icon,
            BuddyIconId::OwOStandard(owo_mux_core::StandardBuddy::Pincer)
        );
        assert_eq!(
            projected[1].icon,
            BuddyIconId::OwOStandard(owo_mux_core::StandardBuddy::OwoBot)
        );
        assert!(projected[1].custom_sprite.is_none());
        assert_eq!(
            projected[2].icon,
            BuddyIconId::OwOStandard(owo_mux_core::StandardBuddy::Neko)
        );

        assert!(!apply_icon_pack_to_all_state(
            &mut buddies,
            &mut app_settings,
            &mut picker,
            &mut pending_remote,
            IconPackId::OwOStandard,
        ));

        buddies.set_species_override(s1, owo_mux_core::BuddySpecies::Hex);
        assert!(apply_icon_pack_to_all_state(
            &mut buddies,
            &mut app_settings,
            &mut picker,
            &mut pending_remote,
            IconPackId::OwOStandard,
        ));
        assert!(!buddies.has_any_sprite_overrides());
        Ok(())
    }

    #[test]
    fn sidebar_drag_escape_key_cancels_only_on_unmodified_escape() -> Result<(), String> {
        let mut drag = SessionDragReorderState::begin(SessionId::new(1), 0, 120.0);
        assert!(drag.is_some());

        for (key, modifiers) in [
            ("a", key_modifiers(false, false, false, false)),
            ("enter", key_modifiers(false, false, false, false)),
            ("escape", key_modifiers(true, false, false, false)),
            ("escape", key_modifiers(false, true, false, false)),
            ("escape", key_modifiers(false, false, true, false)),
            ("escape", key_modifiers(false, false, false, true)),
        ] {
            assert!(
                !handle_sidebar_drag_escape_key(&mut drag, key, modifiers),
                "expected ({key:?}, {modifiers:?}) not to cancel sidebar drag"
            );
            assert!(drag.is_some());
        }

        assert!(handle_sidebar_drag_escape_key(
            &mut drag,
            "escape",
            key_modifiers(false, false, false, false),
        ));
        assert!(drag.is_none());

        assert!(!handle_sidebar_drag_escape_key(
            &mut drag,
            "escape",
            key_modifiers(false, false, false, false),
        ));
        Ok(())
    }

    #[test]
    fn commit_sidebar_drag_drop_reorders_groups_moves_into_folder_and_unfolds_to_root()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut runtime = build_sim_runtime()?;
        let s1 = runtime.spawn_local_session("One".into(), None)?;
        let s2 = runtime.spawn_local_session("Two".into(), None)?;
        let s3 = runtime.spawn_local_session("Three".into(), None)?;
        runtime.focus_session(s1)?;

        let spans = vec![
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::SessionRow {
                    session_id: s1,
                    session_index: 0,
                    folder_id: None,
                },
                top_y_px: 100.0,
                bottom_y_px: 144.0,
            },
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::SessionRow {
                    session_id: s2,
                    session_index: 1,
                    folder_id: None,
                },
                top_y_px: 150.0,
                bottom_y_px: 194.0,
            },
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::SessionRow {
                    session_id: s3,
                    session_index: 2,
                    folder_id: None,
                },
                top_y_px: 200.0,
                bottom_y_px: 244.0,
            },
        ];

        let mut live_saved_slots = HashMap::from([(s1, 0usize), (s2, 1usize), (s3, 2usize)]);
        let mut user_reordered = false;

        let mut sub_threshold_drag = SessionDragReorderState::begin(s1, 0, 120.0);
        if let Some(drag) = sub_threshold_drag.as_mut() {
            assert!(!drag.update_pointer(124.5, &spans, 3));
        }
        assert_eq!(
            commit_sidebar_drag_drop(
                &mut sub_threshold_drag,
                &mut runtime,
                &mut live_saved_slots,
                &mut user_reordered,
            )?,
            SidebarDragCommitOutcome::NoOp
        );
        assert!(sub_threshold_drag.is_none());
        assert!(!user_reordered);
        assert_eq!(live_saved_slots.len(), 3);

        let mut noop_slot_drag = SessionDragReorderState::begin(s1, 0, 120.0);
        if let Some(drag) = noop_slot_drag.as_mut() {
            assert!(drag.update_pointer(126.0, &spans, 3));
        }
        assert_eq!(
            commit_sidebar_drag_drop(
                &mut noop_slot_drag,
                &mut runtime,
                &mut live_saved_slots,
                &mut user_reordered,
            )?,
            SidebarDragCommitOutcome::NoOp
        );
        assert!(noop_slot_drag.is_none());
        assert!(!user_reordered);
        assert_eq!(live_saved_slots.len(), 3);

        let mut closed_session_drag = SessionDragReorderState::begin(SessionId::new(999), 0, 120.0);
        if let Some(drag) = closed_session_drag.as_mut() {
            assert!(drag.update_pointer(240.0, &spans, 3));
        }
        assert_eq!(
            commit_sidebar_drag_drop(
                &mut closed_session_drag,
                &mut runtime,
                &mut live_saved_slots,
                &mut user_reordered,
            )?,
            SidebarDragCommitOutcome::NoOp
        );
        assert!(closed_session_drag.is_none());
        assert!(!user_reordered);

        let mut active_drag = SessionDragReorderState::begin(s1, 0, 120.0);
        if let Some(drag) = active_drag.as_mut() {
            assert!(drag.update_pointer(240.0, &spans, 3));
        }
        assert_eq!(
            commit_sidebar_drag_drop(
                &mut active_drag,
                &mut runtime,
                &mut live_saved_slots,
                &mut user_reordered,
            )?,
            SidebarDragCommitOutcome::Moved
        );
        assert!(active_drag.is_none());
        assert!(user_reordered);
        assert!(live_saved_slots.is_empty());

        let ordered_ids: Vec<SessionId> = runtime
            .controller()
            .sessions()
            .iter()
            .map(|session| session.id)
            .collect();
        assert_eq!(ordered_ids, vec![s2, s3, s1]);
        assert_eq!(runtime.controller().active_session_id(), Some(s1));

        let reordered_spans = vec![
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::SessionRow {
                    session_id: s2,
                    session_index: 0,
                    folder_id: None,
                },
                top_y_px: 100.0,
                bottom_y_px: 144.0,
            },
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::SessionRow {
                    session_id: s3,
                    session_index: 1,
                    folder_id: None,
                },
                top_y_px: 150.0,
                bottom_y_px: 194.0,
            },
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::SessionRow {
                    session_id: s1,
                    session_index: 2,
                    folder_id: None,
                },
                top_y_px: 200.0,
                bottom_y_px: 244.0,
            },
        ];

        let mut group_drag = SessionDragReorderState::begin(s1, 2, 220.0);
        if let Some(drag) = group_drag.as_mut() {
            assert!(drag.update_pointer(122.0, &reordered_spans, 3));
            assert_eq!(
                drag.active_drop_target(),
                Some(&SidebarDropTarget::GroupWithSession(s2))
            );
        }
        let outcome = commit_sidebar_drag_drop(
            &mut group_drag,
            &mut runtime,
            &mut live_saved_slots,
            &mut user_reordered,
        )?;
        let SidebarDragCommitOutcome::CreatedFolder(folder_id) = outcome else {
            return Err(format!("expected CreatedFolder outcome, got {outcome:?}").into());
        };
        assert_eq!(
            runtime
                .controller()
                .session(s2)
                .and_then(|s| s.folder_id.as_deref()),
            Some(folder_id.as_str())
        );
        assert_eq!(
            runtime
                .controller()
                .session(s1)
                .and_then(|s| s.folder_id.as_deref()),
            Some(folder_id.as_str())
        );
        assert_eq!(
            runtime
                .controller()
                .session(s3)
                .and_then(|s| s.folder_id.as_deref()),
            None
        );

        runtime.set_folder_collapsed(&folder_id, true)?;
        let collapsed_spans = vec![
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::FolderHeader {
                    folder_id: folder_id.clone(),
                },
                top_y_px: 60.0,
                bottom_y_px: 92.0,
            },
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::SessionRow {
                    session_id: s3,
                    session_index: 2,
                    folder_id: None,
                },
                top_y_px: 100.0,
                bottom_y_px: 144.0,
            },
        ];
        let mut into_folder_drag = SessionDragReorderState::begin(s3, 2, 120.0);
        if let Some(drag) = into_folder_drag.as_mut() {
            assert!(drag.update_pointer(76.0, &collapsed_spans, 3));
            assert_eq!(
                drag.active_drop_target(),
                Some(&SidebarDropTarget::IntoFolder(folder_id.clone()))
            );
        }
        assert_eq!(
            commit_sidebar_drag_drop(
                &mut into_folder_drag,
                &mut runtime,
                &mut live_saved_slots,
                &mut user_reordered,
            )?,
            SidebarDragCommitOutcome::Moved
        );
        assert_eq!(
            runtime
                .controller()
                .session(s3)
                .and_then(|s| s.folder_id.as_deref()),
            Some(folder_id.as_str())
        );
        assert!(
            runtime
                .controller()
                .folder(&folder_id)
                .is_some_and(|f| !f.collapsed)
        );

        let all_foldered_spans = vec![
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::FolderHeader {
                    folder_id: folder_id.clone(),
                },
                top_y_px: 60.0,
                bottom_y_px: 92.0,
            },
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::SessionRow {
                    session_id: s2,
                    session_index: 0,
                    folder_id: Some(folder_id.clone()),
                },
                top_y_px: 96.0,
                bottom_y_px: 140.0,
            },
        ];
        let mut unfolder_drag = SessionDragReorderState::begin(s2, 0, 118.0);
        if let Some(drag) = unfolder_drag.as_mut() {
            assert!(drag.update_pointer(210.0, &all_foldered_spans, 3));
        }
        assert_eq!(
            commit_sidebar_drag_drop(
                &mut unfolder_drag,
                &mut runtime,
                &mut live_saved_slots,
                &mut user_reordered,
            )?,
            SidebarDragCommitOutcome::Moved
        );
        assert_eq!(
            runtime
                .controller()
                .session(s2)
                .and_then(|s| s.folder_id.as_deref()),
            None
        );
        Ok(())
    }

    #[test]
    fn commit_sidebar_drag_drop_reorders_folders_toggles_sub_threshold_and_suppresses_noops()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut runtime = build_sim_runtime()?;
        let s1 = runtime.spawn_local_session("One".into(), None)?;
        let f1 = runtime.create_folder("Alpha")?;
        let f2 = runtime.create_folder("Beta")?;
        let f3 = runtime.create_folder("Gamma")?;
        runtime.set_session_folder(s1, Some(&f1.id))?;

        let spans = vec![
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::FolderHeader {
                    folder_id: f1.id.clone(),
                },
                top_y_px: 40.0,
                bottom_y_px: 70.0,
            },
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::SessionRow {
                    session_id: s1,
                    session_index: 0,
                    folder_id: Some(f1.id.clone()),
                },
                top_y_px: 74.0,
                bottom_y_px: 114.0,
            },
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::FolderHeader {
                    folder_id: f2.id.clone(),
                },
                top_y_px: 118.0,
                bottom_y_px: 148.0,
            },
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::FolderHeader {
                    folder_id: f3.id.clone(),
                },
                top_y_px: 152.0,
                bottom_y_px: 182.0,
            },
        ];

        let mut live_saved_slots = HashMap::from([(s1, 0usize)]);
        let mut user_reordered = false;

        let mut sub_threshold_drag = SessionDragReorderState::begin_folder(f1.id.clone(), 0, 55.0);
        if let Some(drag) = sub_threshold_drag.as_mut() {
            assert!(!drag.update_pointer(59.0, &spans, 3));
        }
        assert_eq!(
            commit_sidebar_drag_drop(
                &mut sub_threshold_drag,
                &mut runtime,
                &mut live_saved_slots,
                &mut user_reordered,
            )?,
            SidebarDragCommitOutcome::ToggleFolder(f1.id.clone())
        );
        assert!(sub_threshold_drag.is_none());
        assert_eq!(live_saved_slots.len(), 1);

        let mut adjacent_noop_drag = SessionDragReorderState::begin_folder(f1.id.clone(), 0, 55.0);
        if let Some(drag) = adjacent_noop_drag.as_mut() {
            assert!(drag.update_pointer(62.0, &spans, 3));
            assert_eq!(drag.active_drop_target(), None);
        }
        assert_eq!(
            commit_sidebar_drag_drop(
                &mut adjacent_noop_drag,
                &mut runtime,
                &mut live_saved_slots,
                &mut user_reordered,
            )?,
            SidebarDragCommitOutcome::NoOp
        );
        assert!(adjacent_noop_drag.is_none());

        let mut move_up_drag = SessionDragReorderState::begin_folder(f3.id.clone(), 2, 167.0);
        if let Some(drag) = move_up_drag.as_mut() {
            assert!(drag.update_pointer(45.0, &spans, 3));
            assert_eq!(
                drag.active_drop_target(),
                Some(&SidebarDropTarget::InsertFolderBefore {
                    display_slot: 0,
                    folder_slot_index: 0,
                })
            );
        }
        assert_eq!(
            commit_sidebar_drag_drop(
                &mut move_up_drag,
                &mut runtime,
                &mut live_saved_slots,
                &mut user_reordered,
            )?,
            SidebarDragCommitOutcome::Moved
        );
        assert_eq!(
            runtime
                .controller()
                .folders()
                .iter()
                .map(|folder| folder.id.as_str())
                .collect::<Vec<_>>(),
            vec![f3.id.as_str(), f1.id.as_str(), f2.id.as_str()]
        );
        assert_eq!(live_saved_slots.len(), 1);

        let mut missing_folder_drag = SessionDragReorderState::begin_folder("folder-999", 0, 55.0);
        if let Some(drag) = missing_folder_drag.as_mut() {
            assert!(drag.update_pointer(175.0, &spans, 3));
        }
        assert_eq!(
            commit_sidebar_drag_drop(
                &mut missing_folder_drag,
                &mut runtime,
                &mut live_saved_slots,
                &mut user_reordered,
            )?,
            SidebarDragCommitOutcome::NoOp
        );

        let mut escape_drag = SessionDragReorderState::begin_folder(f2.id.clone(), 2, 167.0);
        assert!(handle_sidebar_drag_escape_key(
            &mut escape_drag,
            "escape",
            key_modifiers(false, false, false, false),
        ));
        assert!(escape_drag.is_none());
        Ok(())
    }

    #[test]
    fn sidebar_context_menu_entries_route_background_folder_and_session_targets_with_dynamic_height()
    -> Result<(), CoreError> {
        let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let local_id = HostId::new("local");
        let s1 = controller.create_session(&local_id, "api".into(), None)?;
        let f1 = controller.create_folder("Backend")?;
        let f2 = controller.create_folder("Frontend")?;
        controller.set_folder_collapsed(&f2.id, true)?;

        let agents = AgentRegistry::parse_toml(
            r#"
[agents.mybot]
command = "mybot-cli"
"#,
        )?;
        let installed = HashSet::from(["claude".to_string(), "codex".to_string()]);

        let bg_entries = build_sidebar_context_menu_entries(
            &SidebarContextMenuTarget::PanelBackground,
            &controller,
            &agents,
            "claude",
            &installed,
        );
        assert!(matches!(
            &bg_entries[0],
            SidebarContextMenuEntry::Action {
                label,
                action: SidebarContextMenuAction::CreateFolder,
                ..
            } if label == "New Folder"
        ));
        assert!(matches!(
            &bg_entries[1],
            SidebarContextMenuEntry::Action {
                label,
                action: SidebarContextMenuAction::CreateAgent { profile_id, folder_id: None },
                ..
            } if label == "New Agent (claude)" && profile_id == "claude"
        ));
        assert!(matches!(
            &bg_entries[2],
            SidebarContextMenuEntry::Action {
                label,
                action: SidebarContextMenuAction::CreateSession,
                ..
            } if label == "New Session (Shell)"
        ));
        assert!(bg_entries.iter().any(|entry| matches!(
            entry,
            SidebarContextMenuEntry::Action {
                label,
                action: SidebarContextMenuAction::CreateAgent { profile_id, folder_id: None },
                ..
            } if label == "New Agent: codex" && profile_id == "codex"
        )));
        assert!(bg_entries.iter().any(|entry| matches!(
            entry,
            SidebarContextMenuEntry::Action {
                label,
                action: SidebarContextMenuAction::CreateAgent { profile_id, folder_id: None },
                ..
            } if label == "New Agent: mybot" && profile_id == "mybot"
        )));

        let expanded_folder_entries = build_sidebar_context_menu_entries(
            &SidebarContextMenuTarget::Folder(f1.id.clone()),
            &controller,
            &agents,
            "claude",
            &installed,
        );
        assert!(expanded_folder_entries.iter().any(|entry| matches!(
            entry,
            SidebarContextMenuEntry::Action {
                label,
                action: SidebarContextMenuAction::CreateAgent { profile_id, folder_id: Some(fid) },
                ..
            } if label == "New Agent in Folder (claude)" && profile_id == "claude" && fid == &f1.id
        )));
        assert!(expanded_folder_entries.iter().any(|entry| matches!(
            entry,
            SidebarContextMenuEntry::Action {
                label,
                action: SidebarContextMenuAction::CreateSessionInFolder(id),
                ..
            } if label == "New Session in Folder" && id == &f1.id
        )));
        assert!(expanded_folder_entries.iter().any(|entry| matches!(
            entry,
            SidebarContextMenuEntry::Action {
                label,
                action: SidebarContextMenuAction::ToggleFolderCollapsed(id),
                ..
            } if label == "Collapse Folder" && id == &f1.id
        )));
        assert!(expanded_folder_entries.iter().any(|entry| matches!(
            entry,
            SidebarContextMenuEntry::Action {
                label,
                action: SidebarContextMenuAction::UngroupFolder(id),
                ..
            } if label == "Delete Folder (Keep Sessions)" && id == &f1.id
        )));

        let collapsed_folder_entries = build_sidebar_context_menu_entries(
            &SidebarContextMenuTarget::Folder(f2.id.clone()),
            &controller,
            &agents,
            "claude",
            &installed,
        );
        assert!(collapsed_folder_entries.iter().any(|entry| matches!(
            entry,
            SidebarContextMenuEntry::Action {
                label,
                action: SidebarContextMenuAction::ToggleFolderCollapsed(id),
                ..
            } if label == "Expand Folder" && id == &f2.id
        )));

        let root_session_entries = build_sidebar_context_menu_entries(
            &SidebarContextMenuTarget::Session(s1),
            &controller,
            &agents,
            "claude",
            &installed,
        );
        assert!(root_session_entries.iter().any(|entry| matches!(
            entry,
            SidebarContextMenuEntry::Action {
                action: SidebarContextMenuAction::MoveSessionToFolder(sid, Some(fid)),
                ..
            } if *sid == s1 && fid == &f1.id
        )));
        assert!(!root_session_entries.iter().any(|entry| matches!(
            entry,
            SidebarContextMenuEntry::Action {
                action: SidebarContextMenuAction::MoveSessionToFolder(_, None),
                ..
            }
        )));

        controller.set_session_folder(s1, Some(&f1.id))?;
        let foldered_session_entries = build_sidebar_context_menu_entries(
            &SidebarContextMenuTarget::Session(s1),
            &controller,
            &agents,
            "claude",
            &installed,
        );
        assert!(!foldered_session_entries.iter().any(|entry| matches!(
            entry,
            SidebarContextMenuEntry::Action {
                action: SidebarContextMenuAction::MoveSessionToFolder(_, Some(fid)),
                ..
            } if fid == &f1.id
        )));
        assert!(foldered_session_entries.iter().any(|entry| matches!(
            entry,
            SidebarContextMenuEntry::Action {
                action: SidebarContextMenuAction::MoveSessionToFolder(sid, Some(fid)),
                ..
            } if *sid == s1 && fid == &f2.id
        )));
        assert!(foldered_session_entries.iter().any(|entry| matches!(
            entry,
            SidebarContextMenuEntry::Action {
                label,
                action: SidebarContextMenuAction::MoveSessionToFolder(sid, None),
                ..
            } if label == "Remove from Folder" && *sid == s1
        )));
        assert!(
            estimate_sidebar_context_menu_height(&foldered_session_entries)
                > estimate_sidebar_context_menu_height(&bg_entries)
        );
        Ok(())
    }

    #[test]
    fn resolve_agent_profile_spawn_command_handles_builtins_custom_profiles_and_shell_fallback()
    -> Result<(), CoreError> {
        let agents = AgentRegistry::parse_toml(
            r#"
[agents.mybot]
command = "mybot"
skip_permissions_flag = "--yolo"
"#,
        )?;
        let local_host = Host::local(HostId::new("local"), "Local");
        let remote_host = Host::remote_ssh(HostId::new("devbox"), "Dev Box", "devbox");

        let (claude_id, claude_cmd) = resolve_agent_profile_spawn_command(
            &agents,
            "/opt/homebrew/bin/claude",
            false,
            Some("/work/repo".into()),
            &local_host,
            "/bin/zsh",
        )
        .ok_or_else(|| CoreError::backend("test", "expected claude spawn command"))?;
        assert_eq!(claude_id, "claude");
        assert_eq!(claude_cmd.program.as_deref(), Some("/bin/zsh"));
        assert_eq!(claude_cmd.working_directory.as_deref(), Some("/work/repo"));
        assert!(
            claude_cmd.args.len() == 3 && claude_cmd.args[0] == "-l" && claude_cmd.args[1] == "-c"
        );
        assert!(claude_cmd.args[2].contains("/opt/homebrew/bin"));
        assert!(claude_cmd.args[2].contains("'claude'"));
        assert!(claude_cmd.args[2].contains("exec '/bin/zsh' -l"));

        let (skip_id, skip_cmd) = resolve_agent_profile_spawn_command(
            &agents,
            "mybot",
            true,
            None,
            &remote_host,
            "/bin/zsh",
        )
        .ok_or_else(|| CoreError::backend("test", "expected mybot spawn command"))?;
        assert_eq!(skip_id, "mybot");
        assert_eq!(skip_cmd.program.as_deref(), Some("/bin/zsh"));
        assert!(skip_cmd.args[2].contains("'mybot' '--yolo'"));
        assert!(skip_cmd.args[2].contains("exec ${SHELL:-/bin/zsh} -l"));

        let (zsh_id, zsh_cmd) = resolve_agent_profile_spawn_command(
            &agents,
            "zsh",
            true,
            None,
            &local_host,
            "/bin/zsh",
        )
        .ok_or_else(|| CoreError::backend("test", "expected zsh spawn command"))?;
        assert_eq!(zsh_id, "zsh");
        assert_eq!(zsh_cmd.program, None);
        assert!(zsh_cmd.args.is_empty());

        assert_eq!(
            resolve_agent_profile_spawn_command(
                &agents,
                "nonexistent",
                false,
                None,
                &local_host,
                "/bin/zsh",
            ),
            None
        );

        let controller = CockpitController::new(local_host);
        let path_default_entries = build_sidebar_context_menu_entries(
            &SidebarContextMenuTarget::PanelBackground,
            &controller,
            &agents,
            "/opt/homebrew/bin/claude",
            &HashSet::new(),
        );
        assert!(matches!(
            &path_default_entries[1],
            SidebarContextMenuEntry::Action {
                label,
                action: SidebarContextMenuAction::CreateAgent { profile_id, folder_id: None },
                ..
            } if label == "New Agent (claude)" && profile_id == "claude"
        ));
        Ok(())
    }

    #[test]
    fn restore_startup_sessions_restores_folders_empty_folders_and_agent_profiles_with_fallback()
    -> Result<(), CoreError> {
        let local_id = HostId::new("local");
        let multi = MultiHostSessionBackend::new(
            local_id.clone(),
            crate::local_pty::LocalPtySessionBackend::new(),
        );
        let size = TerminalSize::new(80, 24, 8, 16)?;
        let mut runtime = CockpitRuntime::new(
            Host::local(local_id.clone(), "Local"),
            AppSessionBackend::live(multi),
            size,
            AppTerminalBackend::new_live,
        );
        let mut buddies = BuddiesSliverState::new();
        let mut last_error = None;

        let agents = AgentRegistry::parse_toml(
            r#"
[agents.echo_agent]
command = "true"
"#,
        )?;
        let saved_state = PersistedSessionsState {
            sessions: vec![
                PersistedSession {
                    host_id: local_id.clone(),
                    title: "echo_agent #1".into(),
                    working_directory: Some("/tmp".into()),
                    linked_ticket_id: None,
                    buddy_species: None,
                    buddy_icon: None,
                    custom_buddy_id: None,
                    buddy_note: None,
                    active: true,
                    tmux_pane_id: None,
                    folder_id: Some("folder-1".into()),
                    agent_profile: Some("echo_agent".into()),
                },
                PersistedSession {
                    host_id: local_id.clone(),
                    title: "removed_profile #2".into(),
                    working_directory: Some("/tmp".into()),
                    linked_ticket_id: None,
                    buddy_species: None,
                    buddy_icon: None,
                    custom_buddy_id: None,
                    buddy_note: None,
                    active: false,
                    tmux_pane_id: None,
                    folder_id: None,
                    agent_profile: Some("removed_agent".into()),
                },
            ],
            folders: vec![
                owo_mux_core::SessionFolder {
                    id: "folder-1".into(),
                    name: "Agents".into(),
                    collapsed: false,
                },
                owo_mux_core::SessionFolder {
                    id: "folder-2".into(),
                    name: "Empty Folder".into(),
                    collapsed: true,
                },
            ],
            sidebar_mode: SidebarMode::Expanded,
            dismissed_remote_panes: BTreeMap::new(),
        };

        let _restored = restore_startup_sessions(
            &mut runtime,
            &mut buddies,
            Some(saved_state),
            StartupRestoreOptions {
                home_dir: Some("/tmp"),
                default_sidebar_mode: SidebarMode::Expanded,
                agents: &agents,
                dangerously_skip_permissions: false,
            },
            &mut last_error,
        );

        assert_eq!(last_error, None);
        assert_eq!(runtime.controller().folders().len(), 2);
        assert_eq!(runtime.controller().folders()[1].name, "Empty Folder");
        assert!(runtime.controller().folders()[1].collapsed);
        let sessions = runtime.controller().sessions();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].title, "echo_agent #1");
        assert_eq!(sessions[0].folder_id.as_deref(), Some("folder-1"));
        assert_eq!(sessions[0].agent_profile.as_deref(), Some("echo_agent"));
        assert_eq!(sessions[1].title, "removed_profile #2");
        assert_eq!(sessions[1].folder_id, None);
        assert_eq!(sessions[1].agent_profile.as_deref(), Some("removed_agent"));
        assert_eq!(
            runtime.controller().active_session_id(),
            Some(sessions[0].id)
        );

        for session_id in sessions.iter().map(|s| s.id).collect::<Vec<_>>() {
            let _ = runtime.close_session(session_id);
        }
        Ok(())
    }

    #[test]
    fn commit_sidebar_drag_drop_moving_last_session_out_of_folder_keeps_empty_folder()
    -> Result<(), CoreError> {
        let mut runtime = build_sim_runtime()?;
        let s1 = runtime.spawn_local_session("solo".into(), None)?;
        let folder = runtime.create_folder("Keep Me")?;
        runtime.set_session_folder(s1, Some(&folder.id))?;

        let spans = vec![
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::FolderHeader {
                    folder_id: folder.id.clone(),
                },
                top_y_px: 100.0,
                bottom_y_px: 128.0,
            },
            SidebarItemSpan {
                kind: crate::panels::SidebarSpanKind::SessionRow {
                    session_id: s1,
                    session_index: 0,
                    folder_id: Some(folder.id.clone()),
                },
                top_y_px: 132.0,
                bottom_y_px: 180.0,
            },
        ];

        let mut drag = SessionDragReorderState::begin(s1, 0, 150.0);
        assert!(
            drag.as_mut()
                .is_some_and(|state| state.update_pointer(240.0, &spans, 1))
        );
        let mut slots = HashMap::from([(s1, 0usize)]);
        let mut reordered = false;
        let outcome =
            commit_sidebar_drag_drop(&mut drag, &mut runtime, &mut slots, &mut reordered)?;
        assert_eq!(outcome, SidebarDragCommitOutcome::Moved);
        assert!(reordered);
        assert!(slots.is_empty());
        assert_eq!(
            runtime
                .controller()
                .session(s1)
                .and_then(|s| s.folder_id.as_deref()),
            None
        );
        assert_eq!(runtime.controller().folders().len(), 1);
        assert_eq!(runtime.controller().folders()[0].id, folder.id);
        Ok(())
    }

    #[test]
    fn take_matching_indexed_persisted_remote_preserves_saved_slot_index() {
        let devbox = HostId::new("devbox");
        let mut pending = vec![
            (
                0usize,
                PersistedSession {
                    host_id: devbox.clone(),
                    title: "Top".into(),
                    working_directory: None,
                    linked_ticket_id: None,
                    buddy_species: None,
                    buddy_icon: None,
                    custom_buddy_id: None,
                    buddy_note: None,
                    active: false,
                    tmux_pane_id: Some("%1".into()),
                    folder_id: None,
                    agent_profile: None,
                },
            ),
            (
                3usize,
                PersistedSession {
                    host_id: devbox.clone(),
                    title: "Bottom".into(),
                    working_directory: None,
                    linked_ticket_id: None,
                    buddy_species: None,
                    buddy_icon: None,
                    custom_buddy_id: None,
                    buddy_note: None,
                    active: true,
                    tmux_pane_id: Some("%4".into()),
                    folder_id: None,
                    agent_profile: None,
                },
            ),
        ];

        let matched = take_matching_indexed_persisted_remote(&mut pending, &devbox, "%4");
        assert_eq!(
            matched
                .as_ref()
                .map(|(slot, entry)| (*slot, entry.title.as_str())),
            Some((3, "Bottom"))
        );
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, 0);
        assert_eq!(
            take_matching_indexed_persisted_remote(&mut pending, &devbox, "%4"),
            None
        );
    }

    #[test]
    fn cockpit_right_drawer_layout_widths_match_across_tickets_and_artifact_tabs()
    -> Result<(), CoreError> {
        let mut runtime = build_sim_runtime()?;
        let mut resize = RightPanelResizeState::new();
        let viewport_width = crate::theme::DEFAULT_WINDOW_WIDTH_PX;
        let sidebar_width = crate::theme::SIDEBAR_WIDTH_PX;

        assert_eq!(
            resolve_right_drawer_layout_widths(&resize, None, viewport_width, sidebar_width),
            RightDrawerLayoutWidths {
                open_drawer_width_px: None,
                rendered_panel_width_px: 0.0,
                artifact_right_inset_px: 0.0,
            }
        );

        runtime.select_right_drawer_tab(RightDrawerTab::Tickets)?;
        let tickets_default = resolve_right_drawer_layout_widths(
            &resize,
            runtime.controller().active_right_drawer_tab(),
            viewport_width,
            sidebar_width,
        );
        assert_eq!(
            tickets_default,
            RightDrawerLayoutWidths {
                open_drawer_width_px: Some(crate::theme::TICKETS_PANEL_WIDTH_PX),
                rendered_panel_width_px: crate::theme::TICKETS_PANEL_WIDTH_PX,
                artifact_right_inset_px: 0.0,
            }
        );

        runtime.select_right_drawer_tab(RightDrawerTab::Artifact)?;
        let artifact_default = resolve_right_drawer_layout_widths(
            &resize,
            runtime.controller().active_right_drawer_tab(),
            viewport_width,
            sidebar_width,
        );
        assert_eq!(
            artifact_default,
            RightDrawerLayoutWidths {
                open_drawer_width_px: Some(crate::theme::TICKETS_PANEL_WIDTH_PX),
                rendered_panel_width_px: crate::theme::TICKETS_PANEL_WIDTH_PX,
                artifact_right_inset_px: crate::theme::TICKETS_PANEL_WIDTH_PX,
            }
        );

        assert_eq!(
            resize.handle_divider_mouse_down(
                RightDrawerTab::Tickets,
                1064.0,
                1,
                viewport_width,
                sidebar_width,
            ),
            ResizeDividerMouseDownOutcome::StartedDrag
        );
        assert!(resize.handle_mouse_move(964.0, true, viewport_width, sidebar_width));
        assert!(resize.end_drag());
        let expected_resized = crate::theme::TICKETS_PANEL_WIDTH_PX + 100.0;

        runtime.select_right_drawer_tab(RightDrawerTab::Tickets)?;
        assert_eq!(
            resolve_right_drawer_layout_widths(
                &resize,
                runtime.controller().active_right_drawer_tab(),
                viewport_width,
                sidebar_width,
            ),
            RightDrawerLayoutWidths {
                open_drawer_width_px: Some(expected_resized),
                rendered_panel_width_px: expected_resized,
                artifact_right_inset_px: 0.0,
            }
        );

        runtime.select_right_drawer_tab(RightDrawerTab::Artifact)?;
        assert_eq!(
            resolve_right_drawer_layout_widths(
                &resize,
                runtime.controller().active_right_drawer_tab(),
                viewport_width,
                sidebar_width,
            ),
            RightDrawerLayoutWidths {
                open_drawer_width_px: Some(expected_resized),
                rendered_panel_width_px: expected_resized,
                artifact_right_inset_px: expected_resized,
            }
        );

        assert_eq!(
            resize.handle_divider_mouse_down(
                RightDrawerTab::Artifact,
                964.0,
                2,
                viewport_width,
                sidebar_width,
            ),
            ResizeDividerMouseDownOutcome::ResetToDefault
        );
        assert_eq!(
            resolve_right_drawer_layout_widths(
                &resize,
                runtime.controller().active_right_drawer_tab(),
                viewport_width,
                sidebar_width,
            ),
            RightDrawerLayoutWidths {
                open_drawer_width_px: Some(crate::theme::TICKETS_PANEL_WIDTH_PX),
                rendered_panel_width_px: crate::theme::TICKETS_PANEL_WIDTH_PX,
                artifact_right_inset_px: crate::theme::TICKETS_PANEL_WIDTH_PX,
            }
        );
        runtime.select_right_drawer_tab(RightDrawerTab::Tickets)?;
        assert_eq!(
            resolve_right_drawer_layout_widths(
                &resize,
                runtime.controller().active_right_drawer_tab(),
                viewport_width,
                sidebar_width,
            ),
            RightDrawerLayoutWidths {
                open_drawer_width_px: Some(crate::theme::TICKETS_PANEL_WIDTH_PX),
                rendered_panel_width_px: crate::theme::TICKETS_PANEL_WIDTH_PX,
                artifact_right_inset_px: 0.0,
            }
        );
        Ok(())
    }

    #[test]
    fn close_session_confirm_modal_transitions_key_routing_and_prompt_formatting() {
        let target_id = SessionId::new(42);
        let modal = CloseSessionConfirmModal::new(target_id, "OwO Mux", "devbox");
        assert_eq!(modal.prompt_title(), r#"Close Session "OwO Mux" (devbox)?"#);

        assert_eq!(
            resolve_interactive_close_decision(true, target_id, Some(("OwO Mux", "devbox"))),
            InteractiveCloseDecision::Prompt(modal.clone())
        );
        assert_eq!(
            resolve_interactive_close_decision(false, target_id, Some(("OwO Mux", "devbox"))),
            InteractiveCloseDecision::CloseImmediately(target_id)
        );
        assert_eq!(
            resolve_interactive_close_decision(true, target_id, None),
            InteractiveCloseDecision::IgnoreMissing
        );
        assert_eq!(
            resolve_interactive_close_decision(false, target_id, None),
            InteractiveCloseDecision::IgnoreMissing
        );

        let plain = key_modifiers(false, false, false, false);
        let cmd_only = key_modifiers(true, false, false, false);
        let shift_only = key_modifiers(false, false, false, true);
        let ctrl_only = key_modifiers(false, true, false, false);
        let alt_only = key_modifiers(false, false, true, false);

        assert_eq!(
            resolve_close_session_confirm_key("escape", plain),
            CloseSessionConfirmKeyAction::Cancel
        );
        assert_eq!(
            resolve_close_session_confirm_key("enter", plain),
            CloseSessionConfirmKeyAction::Confirm
        );
        assert_eq!(
            resolve_close_session_confirm_key("q", cmd_only),
            CloseSessionConfirmKeyAction::PassThrough
        );
        assert_eq!(
            resolve_close_session_confirm_key("Q", cmd_only),
            CloseSessionConfirmKeyAction::PassThrough
        );
        for (key, mods) in [
            ("w", cmd_only),
            ("k", cmd_only),
            ("enter", shift_only),
            ("enter", cmd_only),
            ("escape", shift_only),
            ("escape", ctrl_only),
            ("escape", alt_only),
            ("space", plain),
            ("y", plain),
            ("a", plain),
            ("backspace", plain),
        ] {
            assert_eq!(
                resolve_close_session_confirm_key(key, mods),
                CloseSessionConfirmKeyAction::Consume,
                "expected confirm modal to capture {key} {mods:?}"
            );
        }

        let mut stale_pending = Some(modal);
        assert!(!clear_close_confirm_for_session(
            &mut stale_pending,
            SessionId::new(99)
        ));
        assert!(stale_pending.is_some());
        assert!(clear_close_confirm_for_session(
            &mut stale_pending,
            target_id
        ));
        assert!(stale_pending.is_none());
    }

    #[test]
    fn compute_sessions_cwd_hash_detects_session_title_changes_for_debounced_persistence()
    -> Result<(), CoreError> {
        let local_id = HostId::new("local");
        let mut controller = CockpitController::new(Host::local(local_id.clone(), "Local"));
        let session_id = controller.create_session(&local_id, "zsh".into(), None)?;

        let initial_hash = compute_sessions_cwd_hash(&controller);
        controller.set_session_title(session_id, "zsh".into())?;
        assert_eq!(compute_sessions_cwd_hash(&controller), initial_hash);

        controller.set_session_title(session_id, "Auth Refactor".into())?;
        let renamed_hash = compute_sessions_cwd_hash(&controller);
        assert_ne!(renamed_hash, initial_hash);
        Ok(())
    }

    #[test]
    fn cached_host_usage_detects_idle_stale_transition_and_throttles_offline_errors() {
        use owo_mux_core::AgentUsageMetrics;

        let mut cache: BTreeMap<HostId, CachedHostUsage> = BTreeMap::new();
        let host = HostId::new("devbox");
        let t0 = Instant::now();
        let sample = UsageCacheState::Available(AgentUsageMetrics {
            epoch_secs: 1_000,
            five_hour_percent: 32.0,
            five_hour_reset: "3h36m".into(),
            seven_day_percent: 5.0,
            seven_day_reset: "6d8h".into(),
            pace_percent: 4,
        });

        assert!(CachedHostUsage::record_success(
            &mut cache,
            host.clone(),
            sample.clone(),
            1_295,
            t0,
        ));
        assert!(!cache[&host].last_notified_stale);

        let t1 = t0 + Duration::from_secs(10);
        assert!(CachedHostUsage::record_success(
            &mut cache,
            host.clone(),
            sample.clone(),
            1_305,
            t1,
        ));
        assert!(cache[&host].last_notified_stale);

        let t2 = t1 + Duration::from_secs(10);
        assert!(!CachedHostUsage::record_success(
            &mut cache,
            host.clone(),
            sample.clone(),
            1_315,
            t2,
        ));

        let mut offline_cache: BTreeMap<HostId, CachedHostUsage> = BTreeMap::new();
        assert!(CachedHostUsage::record_success(
            &mut offline_cache,
            host.clone(),
            sample.clone(),
            1_295,
            t0,
        ));
        let (changed_offline, first_log) = CachedHostUsage::record_failure(
            &mut offline_cache,
            host.clone(),
            "ssh timed out".into(),
            1_305,
            t1,
        );
        assert!(changed_offline);
        assert_eq!(first_log.as_deref(), Some("ssh timed out"));
        assert_eq!(offline_cache[&host].state, sample);
        assert!(offline_cache[&host].last_notified_stale);

        let (changed_again, dup_log) = CachedHostUsage::record_failure(
            &mut offline_cache,
            host.clone(),
            "ssh timed out".into(),
            1_315,
            t1 + Duration::from_secs(2),
        );
        assert!(!changed_again);
        assert!(dup_log.is_none());

        let delay = offline_cache[&host].remaining_throttle_delay(
            Duration::from_millis(STATUS_BAR_USAGE_REFRESH_INTERVAL_MS),
            t1 + Duration::from_secs(3),
        );
        assert_eq!(delay, Some(Duration::from_secs(9)));
    }

    #[test]
    fn route_panel_dirty_mask_isolates_terminal_ambient_buddy_status_bar_and_drawer_frames() {
        let idle = route_panel_dirty_mask(FrameDirtyInputs::default());
        assert!(idle.is_empty());

        let terminal_only = route_panel_dirty_mask(FrameDirtyInputs {
            active_terminal_dirty: true,
            ..Default::default()
        });
        assert_eq!(terminal_only, PanelDirtyMask::TERMINAL);
        assert!(!terminal_only.contains(PanelDirtyMask::SIDEBAR));
        assert!(!terminal_only.contains(PanelDirtyMask::AMBIENT));
        assert!(!terminal_only.contains(PanelDirtyMask::RIGHT_DRAWER));
        assert!(!terminal_only.contains(PanelDirtyMask::STATUS_BAR));
        assert!(!terminal_only.contains(PanelDirtyMask::SHELL_CHROME));

        let ambient_only = route_panel_dirty_mask(FrameDirtyInputs {
            ambient_tick_changed: true,
            ..Default::default()
        });
        assert_eq!(ambient_only, PanelDirtyMask::AMBIENT);
        assert!(!ambient_only.contains(PanelDirtyMask::TERMINAL));
        assert!(!ambient_only.contains(PanelDirtyMask::SIDEBAR));

        let buddy_sidebar_only = route_panel_dirty_mask(FrameDirtyInputs {
            buddy_tick_changed: true,
            buddy_overlay_visible: false,
            ..Default::default()
        });
        assert_eq!(buddy_sidebar_only, PanelDirtyMask::SIDEBAR);
        assert!(!buddy_sidebar_only.contains(PanelDirtyMask::TERMINAL));
        assert!(!buddy_sidebar_only.contains(PanelDirtyMask::SHELL_CHROME));

        let breathing_sidebar_only = route_panel_dirty_mask(FrameDirtyInputs {
            sidebar_breathing_tick_changed: true,
            ..Default::default()
        });
        assert_eq!(breathing_sidebar_only, PanelDirtyMask::SIDEBAR);
        assert!(!breathing_sidebar_only.contains(PanelDirtyMask::TERMINAL));
        assert!(!breathing_sidebar_only.contains(PanelDirtyMask::RIGHT_DRAWER));
        assert!(!breathing_sidebar_only.contains(PanelDirtyMask::SHELL_CHROME));

        let buddy_with_overlay = route_panel_dirty_mask(FrameDirtyInputs {
            buddy_tick_changed: true,
            buddy_overlay_visible: true,
            ..Default::default()
        });
        assert_eq!(
            buddy_with_overlay,
            PanelDirtyMask::SIDEBAR.union(PanelDirtyMask::SHELL_CHROME)
        );
        assert!(!buddy_with_overlay.contains(PanelDirtyMask::TERMINAL));
        assert!(!buddy_with_overlay.contains(PanelDirtyMask::AMBIENT));

        let chrome_only = route_panel_dirty_mask(FrameDirtyInputs {
            chrome_dirty: true,
            ..Default::default()
        });
        assert_eq!(
            chrome_only,
            PanelDirtyMask::SIDEBAR
                .union(PanelDirtyMask::RIGHT_DRAWER)
                .union(PanelDirtyMask::STATUS_BAR)
        );
        assert!(!chrome_only.contains(PanelDirtyMask::TERMINAL));
        assert!(!chrome_only.contains(PanelDirtyMask::AMBIENT));

        let status_only = route_panel_dirty_mask(FrameDirtyInputs {
            status_bar_changed: true,
            system_monitor_visible: false,
            ..Default::default()
        });
        assert_eq!(status_only, PanelDirtyMask::STATUS_BAR);
        assert!(!status_only.contains(PanelDirtyMask::TERMINAL));

        let status_with_monitor = route_panel_dirty_mask(FrameDirtyInputs {
            status_bar_changed: true,
            system_monitor_visible: true,
            ..Default::default()
        });
        assert_eq!(
            status_with_monitor,
            PanelDirtyMask::STATUS_BAR.union(PanelDirtyMask::SHELL_CHROME)
        );
        assert!(!status_with_monitor.contains(PanelDirtyMask::TERMINAL));

        let drawer_only = route_panel_dirty_mask(FrameDirtyInputs {
            artifact_reload_changed: true,
            ..Default::default()
        });
        assert_eq!(drawer_only, PanelDirtyMask::RIGHT_DRAWER);
        assert!(!drawer_only.contains(PanelDirtyMask::TERMINAL));

        let toast_only = route_panel_dirty_mask(FrameDirtyInputs {
            toast_changed: true,
            ..Default::default()
        });
        assert_eq!(toast_only, PanelDirtyMask::SHELL_CHROME);
        assert!(!toast_only.contains(PanelDirtyMask::TERMINAL));
        assert!(!toast_only.contains(PanelDirtyMask::SIDEBAR));
        assert!(!toast_only.contains(PanelDirtyMask::AMBIENT));
    }

    #[test]
    fn easter_egg_header_click_state_unlocks_once_and_is_idempotent() {
        let mut tracker = EasterEggClickTracker::new();
        let mut settings = AppSettings::default();
        assert!(!settings.easter_egg_packs_unlocked);

        for click in 1..8u64 {
            assert_eq!(
                apply_easter_egg_click_state(&mut tracker, &mut settings, click * 150),
                EasterEggHeaderOutcome::InProgress
            );
            assert!(!settings.easter_egg_packs_unlocked);
        }
        assert_eq!(
            apply_easter_egg_click_state(&mut tracker, &mut settings, 8 * 150),
            EasterEggHeaderOutcome::NewlyUnlocked
        );
        assert!(settings.easter_egg_packs_unlocked);

        for click in 1..8u64 {
            assert_eq!(
                apply_easter_egg_click_state(&mut tracker, &mut settings, 5_000 + click * 150),
                EasterEggHeaderOutcome::InProgress
            );
        }
        assert_eq!(
            apply_easter_egg_click_state(&mut tracker, &mut settings, 5_000 + 8 * 150),
            EasterEggHeaderOutcome::AlreadyUnlocked
        );
        assert!(settings.easter_egg_packs_unlocked);
    }

    #[test]
    fn resolve_buddy_character_by_id_finds_standalone_and_local_pack_characters()
    -> Result<(), Box<dyn std::error::Error>> {
        let grid = owo_mux_core::CustomSpriteGrid::new(2, 2, vec![255u8; 16])?;
        let standalone = Arc::new(CustomBuddyCharacter::new(
            "pixel_fox".into(),
            "Pixel Fox".into(),
            vec![grid.clone()],
            vec![grid.clone()],
            vec![grid.clone()],
            vec![grid.clone()],
        ));
        let pack_char = Arc::new(CustomBuddyCharacter::new(
            "pack:retro-pack:demo-pal".into(),
            "Demo Pal".into(),
            vec![grid.clone()],
            vec![grid.clone()],
            vec![grid.clone()],
            vec![grid],
        ));
        let mut custom = BTreeMap::new();
        custom.insert("pixel_fox".to_string(), Arc::clone(&standalone));
        let packs = vec![Arc::new(LocalBuddyPack::new(
            "retro-pack".into(),
            "Retro Pack".into(),
            None,
            true,
            vec![Arc::clone(&pack_char)],
        ))];

        assert_eq!(
            resolve_buddy_character_by_id(&custom, &packs, "pixel_fox"),
            Some(standalone)
        );
        assert_eq!(
            resolve_buddy_character_by_id(&custom, &packs, "pack:retro-pack:demo-pal"),
            Some(pack_char)
        );
        assert_eq!(
            resolve_buddy_character_by_id(&custom, &packs, "pack:retro-pack:missing"),
            None
        );
        Ok(())
    }

    #[test]
    fn cursor_blink_gating_is_strictly_zero_hz_when_off_unfocused_inactive_or_hidden() {
        let mut cursor = TerminalCursor::new(0, 0, true);
        cursor.blinking = false;
        assert!(!should_blink_terminal_cursor(true, true, Some(cursor), None));
        assert!(!should_blink_terminal_cursor(
            true,
            true,
            Some(cursor),
            Some(false)
        ));
        assert!(should_blink_terminal_cursor(
            true,
            true,
            Some(cursor),
            Some(true)
        ));
        assert!(!should_blink_terminal_cursor(
            false,
            true,
            Some(cursor),
            Some(true)
        ));
        assert!(!should_blink_terminal_cursor(
            true,
            false,
            Some(cursor),
            Some(true)
        ));
        assert!(!should_blink_terminal_cursor(true, true, None, Some(true)));

        cursor.blinking = true;
        assert!(should_blink_terminal_cursor(true, true, Some(cursor), None));
        assert!(!should_blink_terminal_cursor(
            true,
            true,
            Some(cursor),
            Some(false)
        ));

        cursor.visible = false;
        assert!(!should_blink_terminal_cursor(
            true,
            true,
            Some(cursor),
            Some(true)
        ));

        let mut legacy = AppSettings {
            terminal_font_size_px: 18,
            ..AppSettings::default()
        };
        sync_app_settings_terminal_font_size(&mut legacy);
        assert_eq!(legacy.terminal_font_size_px, 18);
        assert_eq!(legacy.terminal.font_size_px, 18);
    }

    #[test]
    fn local_artifact_reconcile_prunes_missing_restores_recreated_and_caps_missing_archive()
    -> Result<(), Box<dyn std::error::Error>> {
        let size = TerminalSize::new(120, 24, 8, 16)?;
        let mut runtime = CockpitRuntime::new(
            Host::local(HostId::new("local"), "Local"),
            SimSessionBackend::new(),
            size,
            |sz| Ok(SimTerminalBackend::new(sz)),
        );
        let temp_dir = std::env::temp_dir().join(format!(
            "owo-mux-local-reconcile-test-{}",
            std::process::id()
        ));
        struct CleanupDir(PathBuf);
        impl Drop for CleanupDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir)?;
        let _cleanup = CleanupDir(temp_dir.clone());

        let file_a = temp_dir.join("alpha.html");
        let file_b = temp_dir.join("beta.html");
        std::fs::write(&file_a, b"<html>alpha</html>")?;
        std::fs::write(&file_b, b"<html>beta</html>")?;

        let s1 = runtime.spawn_local_session(
            "local-agent".into(),
            Some(temp_dir.to_string_lossy().into_owned()),
        )?;
        runtime.focus_session(s1)?;
        runtime.session_backend_mut().push_output(
            s1,
            format!(
                "One {}\r\nTwo {}\r\n",
                file_a.to_string_lossy(),
                file_b.to_string_lossy()
            )
            .into_bytes(),
        )?;
        runtime.pump_events_detailed_at(100)?;
        assert_eq!(runtime.session_artifacts(s1).len(), 2);

        let initial = reconcile_local_session_artifacts(&mut runtime, s1);
        assert!(initial.pruned.is_empty());
        assert_eq!(initial.restored_count, 0);

        std::fs::remove_file(&file_a)?;
        let after_delete = reconcile_local_session_artifacts(&mut runtime, s1);
        assert_eq!(after_delete.pruned.len(), 1);
        assert_eq!(after_delete.pruned[0].title, "alpha");
        assert_eq!(after_delete.restored_count, 0);
        assert_eq!(runtime.session_artifacts(s1).len(), 1);
        assert_eq!(runtime.session_artifacts(s1)[0].title, "beta");
        assert_eq!(runtime.missing_session_artifacts(s1).len(), 1);

        std::fs::write(&file_a, b"<html>alpha restored</html>")?;
        let after_recreate = reconcile_local_session_artifacts(&mut runtime, s1);
        assert!(after_recreate.pruned.is_empty());
        assert_eq!(after_recreate.restored_count, 1);
        assert_eq!(runtime.session_artifacts(s1).len(), 2);
        assert!(runtime.missing_session_artifacts(s1).is_empty());
        assert_eq!(runtime.session_artifacts(s1)[0].title, "beta");
        assert_eq!(runtime.session_artifacts(s1)[1].title, "alpha");

        assert_eq!(
            check_local_artifact_existence("./relative-without-cwd.html", None),
            LocalArtifactExistence::Unknown
        );

        let s2 = runtime.spawn_local_session("cap-session".into(), None)?;
        for idx in 0..(owo_mux_core::MAX_ARTIFACTS_PER_SESSION + 5) {
            let missing_path = temp_dir.join(format!("missing-{idx}.html"));
            runtime.session_backend_mut().push_output(
                s2,
                format!("Missing {}\r\n", missing_path.to_string_lossy()).into_bytes(),
            )?;
            runtime.pump_events_detailed_at(200 + (idx as u64) * 10)?;
            let outcome = reconcile_local_session_artifacts(&mut runtime, s2);
            assert_eq!(outcome.pruned.len(), 1);
        }
        assert_eq!(runtime.session_artifacts(s2), &[]);
        assert_eq!(
            runtime.missing_session_artifacts(s2).len(),
            owo_mux_core::MAX_ARTIFACTS_PER_SESSION
        );

        Ok(())
    }

    #[test]
    fn build_addon_lifecycle_process_disables_homebrew_auto_update_only_for_brew() {
        let brew_cmd = build_addon_lifecycle_process(
            Path::new("/opt/homebrew/bin/brew"),
            "brew",
            &["install", "--cask", "owo-workshop/tap/owo-speak"],
        );
        let brew_envs: Vec<(String, Option<String>)> = brew_cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|val| val.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert!(
            brew_envs.contains(&(
                "HOMEBREW_NO_AUTO_UPDATE".to_string(),
                Some("1".to_string())
            ))
        );
        assert!(
            brew_envs.contains(&("HOMEBREW_NO_ENV_HINTS".to_string(), Some("1".to_string())))
        );

        let owo_cmd = build_addon_lifecycle_process(
            Path::new("/opt/homebrew/bin/owo"),
            "owo",
            &["install", "speak"],
        );
        assert_eq!(owo_cmd.get_envs().count(), 0);
    }
}
