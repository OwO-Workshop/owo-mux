use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, AnyView, AnyWindowHandle, App, Bounds, Context, CursorStyle, DispatchPhase, Entity,
    FocusHandle, FontWeight, KeyDownEvent, ModifiersChangedEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, PromptLevel, Size, StyleRefinement, Subscription,
    Task, WeakEntity, Window, canvas, div, prelude::*, px, rgb,
};
#[cfg(test)]
use gpui::{ScrollDelta, ScrollWheelEvent};
use owo_mux_core::{
    AMBIENT_TARGET_FPS, ActiveAssetSelections, ActiveRepoResolution, AddonLifecycleAction,
    AgentContextSnapshot, AgentRegistry, AgyQuotaSnapshot, AmbientPreset, AmbientSliverState,
    AmbientSnapshotInput, AmbientWebViewAction, AppSettings, ArtifactError, ArtifactOpenRoute,
    ArtifactResolver, ArtifactStateSnapshot, ArtifactTarget, AssetFileChange, AssetRegistry,
    AttentionColorUpdate, BridgesConfig, BuddyIconId, BuddySpriteCommand, BuiltInWebViewMessage,
    ClickCursorTrigger, CockpitController, CockpitRuntime, CockpitStateSnapshot, ConfiguredMuxApp,
    ContextDrawerWasmPluginSummary, ContextPluginId, ControlCommand, ControlError, CoreError,
    CustomAmbientSummary, CustomBuddyCharacter, CycleDirection, DAILY_AUDIT_REFRESH_INTERVAL_MS,
    DEBUG_HUD_BAR_COUNT, DEBUG_HUD_REFRESH_INTERVAL_MS, DEBUG_MODE_REQUIRED_ERROR,
    DEFAULT_AGENT_FALLBACK, DEFAULT_SPEAK_LIST_LIMIT, DEFAULT_TERMINAL_FONT_SIZE_PX,
    DebugBenchmarkSuiteReport, DebugHudSnapshot, DefaultSidebarMode, DetectedAgentKind,
    DiscoveredArtifact, DiscoveredArtifactTarget, DispatchLauncherSnapshot, DispatchPlan,
    DispatchRequest, EasterEggClickOutcome, EasterEggClickTracker, EcosystemStatusBadge,
    ExternalAppTarget, FocusTarget, FrameTimingRingBuffer, Host, HostConnectionStatus, HostId,
    HostKind, IconPackId, JsonValue, KeepAliveController, KeyModifiers, LayoutPreset,
    LocalBuddyPack, LocalBuddyPackAsset, MAX_CONTROL_STATE_DISCOVERED_ARTIFACTS,
    MAX_TERMINAL_SNAPSHOT_LINES_PER_SESSION, MAX_TERMINAL_SNAPSHOT_TOTAL_ITEMS,
    MUX_CONFIG_FILE_NAME, McpConfig, McpPolicy, McpPolicyLoadOutcome, MuxBuiltInSurface,
    MuxLiveStateSnapshot, NotificationSettingsUpdate, OWO_SHARED_CONFIG_FILE_NAME, OwOAddonId,
    OwOUiSurface, OwOUiWebViewTarget, OwoMuxConfig, PaletteActionKind, PaletteArtifactAction,
    PaletteCategory, PaletteItem, PaletteItemKind, PaletteKeyAction, PalettePrefixFilter,
    PanelSlot, PersistedSession, PersistedSessionsState, PowerAssertion, PowerSource,
    PtyThroughputTracker, PumpOutcome, QuotaProvider, RegisteredWasmPanel, RemoteHostConfig,
    RepoSlug, ResolvedArtifact, RightDrawerTab, SPEAK_BG_PROBE_INTERVAL_MS,
    STATUS_BAR_USAGE_REFRESH_INTERVAL_MS, SYSTEM_MONITOR_POLL_INTERVAL_MS, ScreenshotWindow,
    SessionBackend, SessionHistory, SessionHistoryEntry, SessionHistoryError, SessionId,
    SessionStatus, SessionTerminalTextSnapshot, SessionTrackerAction, SessionTrackerItem,
    SettingsStateSnapshot, SettingsTab, SidebarMenuTarget, SidebarMode, SmartCopyTarget,
    SpeakBridgeError, SpeakBridgePort, SpeakRefreshDecision, SpeakStoreFingerprint, SpeakTabMode,
    StatusBarAuditPill, StatusBarInput, StatusBarSettingsUpdate, TERMINAL_FONT_SIZE_STEP_PX,
    TICKET_SYNC_STALE_THRESHOLD_MS, TerminalBackend, TerminalBridgeConfig, TerminalCursor,
    TerminalKeyInput, TerminalLinkSpan, TerminalMouseAction, TerminalMouseButton,
    TerminalMouseEvent, TerminalMouseSurface, TerminalScroll, TerminalSettings,
    TerminalSettingsUpdate, TerminalSize, ThemeColors, ThemeOverrides, ThemePreset, TicketFilter,
    TicketId, TicketRecord, TicketSyncPhase, TicketsConfig, TicketsStateSnapshot, TmuxPaneInfo,
    ToastAction, ToastActionButton, ToastCenter, ToastClickOutcome, ToastId, ToastKind,
    ToastPushOutcome, ToastRequest, UiHeartbeat, UiNavigationTarget, UiStateSnapshot,
    UnattachedPaneItem, UnixSpeakBridgeClient, UsageCacheState, WebViewBounds,
    WindowsStateSnapshot, add_remote_host_to_config_path_with_hook, apply_buddy_note_command,
    apply_buddy_sprite_command, apply_layout_to_runtime, apply_restored_session_metadata,
    artifact_kind_wire_name, auto_session_title_from_working_directory,
    build_ambient_webview_snapshot, build_attach_pane_palette_item, build_daily_audit_nudge_prompt,
    build_reopen_session_palette_item, build_sidebar_app_menu_items, build_sidebar_menu_items,
    build_terminal_text_palette_items, build_ticket_dispatch_prompt,
    capture_closed_session_history_entry, capture_persisted_sessions_preserving_order,
    center_view_for_session, clamp_terminal_font_size_px, clear_dismissed_remote_pane,
    current_epoch_ms, debug_hud_next_deadline_ms, decode_working_directory_path,
    default_ambient_state_path, default_assets_dir, default_owo_config_dir,
    default_session_history_path, default_sessions_state_path, default_settings_path,
    detect_owo_speak_installed, encode_primary_screen_cmd_shortcut, evaluate_speak_refresh_tick,
    execute_get_session_status, execute_list_sessions, execute_read_terminal, execute_send_keys,
    expand_tilde_path, extract_logical_line_at, extract_word_at, file_url_to_html_path,
    find_matching_session_for_configured_app, format_dropped_paths, format_shell_path,
    group_tickets, handle_removed_keep_alive_popover, is_bare_hostname_title,
    is_custom_tmux_window_name, is_safe_openable_url, is_ticket_sync_stale, is_unsafe_paste,
    is_valid_agent_command, load_ambient_state, load_app_settings_or_default,
    load_default_configured_mux_apps, load_default_mcp_policy, load_session_history,
    load_sessions_state, load_theme_preset_from_config_dir, match_configured_repo_for_dir,
    merge_repo_ticket_records, merge_session_telemetry_with_structured,
    normalize_html_artifact_path, open_artifact_in_browser_response, open_ui_surface_response,
    parse_local_pack_character_id, persisted_adoption_target_index,
    plan_worktree_dispatch_with_registry, probe_speak_store_fingerprint,
    project_mux_live_state_with_context, project_status_bar_audit_pill,
    project_status_bar_folder_name, project_status_bar_for_agent, quota_provider_for_agent,
    record_dismissed_remote_pane, remove_remote_host_from_config_path_with_hook,
    resolve_active_context_plugin, resolve_active_session_repo, resolve_addon_lifecycle_command,
    resolve_and_parse_ghostty_import, resolve_cmd_hover_link, resolve_created_session_title,
    resolve_launch_invocation, resolve_owo_cli_binary, resolve_relative_artifact_path,
    resolve_restored_working_directory, resolve_session_tracker_action, resolve_smart_copy_target,
    resolve_speak_tab_enabled, resolve_target_session_id, sanitize_speak_terminal_insert_text,
    select_agy_quota_pool_for_model, serialize_ambient_state, serialize_ambients_list_payload,
    serialize_app_settings, serialize_attention_result, serialize_buddy_sprites_list_payload,
    serialize_close_result, serialize_cockpit_state, serialize_configured_apps_payload,
    serialize_cycle_result, serialize_debug_hud_toggle_payload, serialize_dismiss_toasts_payload,
    serialize_dispatch_launcher_payload, serialize_dispatch_result,
    serialize_ghostty_import_payload, serialize_keep_alive_payload,
    serialize_launch_configured_app_payload, serialize_launch_preset_payload,
    serialize_layout_payload, serialize_navigate_ui_payload, serialize_palettes_list_payload,
    serialize_panels_payload, serialize_presets_list_payload, serialize_save_preset_payload,
    serialize_send_toast_payload, serialize_session_history, serialize_sessions_state,
    serialize_settings_state_payload, serialize_terminal_themes_payload, serialize_tickets_payload,
    serialize_tickets_state_payload, session_id_to_json, should_auto_adopt_discovered_remote_pane,
    should_auto_refresh_visible_tickets, should_probe_speak_bridge, speak_next_deadline_ms,
    tickets_next_deadline_ms, validate_font_family,
};

use owo_mux_core::{
    KanbanSnapshotInput, KanbanWebViewAction, SessionTrackerSnapshotInput,
    SessionTrackerWebViewAction, SystemMonitorHostSummary, SystemMonitorSnapshotInput,
    SystemMonitorWebViewAction, WorkspacePreset, build_kanban_webview_snapshot,
    build_session_tracker_webview_snapshot, build_system_monitor_webview_snapshot,
    built_in_surface_session_ids, default_workspace_presets_dir, delete_workspace_preset,
    is_built_in_surface_active, list_workspace_presets, mux_settings_session_ids,
    mux_settings_ui_state, plan_mux_settings_open, plan_preset_launch,
    resolve_workspace_preset_sessions, save_workspace_preset, snapshot_workspace_preset,
};

use crate::agent_shim::{apply_harness_status_line, apply_local_session_id, status_line_launcher};
use crate::app_adapters::{
    AppBellPlayer, AppPowerAssertion, AppSessionBackend, AppTerminalBackend,
};
use crate::apply_startup_app_settings;
use crate::artifact_share::{
    ArtifactShareDispatch, center_artifact_share_key, discovered_artifact_share_key,
    plan_discovered_artifact_share, publish_html_artifact_gist,
};
use crate::artifact_snapshot::{
    ArtifactSnapshotCache, ArtifactSnapshotCacheKey, CapturedArtifactSnapshot,
    OffscreenArtifactSnapshotter,
};
use crate::buddy_sprites::{decode_pack_strip_png, decode_rgba_png};
use crate::clipboard_writer::ClipboardWriter;
use crate::config_watcher::{ConfigDirWatcher, ConfigReloadEvent};
use crate::control_socket::{self, PtySessionPidProvider, UnixControlListener};
use crate::file_drop::{
    cleanup_materialized_drop_paths, default_drop_cache_dir, format_staging_status_banner,
    next_drop_id, stage_dropped_paths_to_remote,
};
use crate::file_index::join_workspace_path;
use crate::gh_tickets::{GhTicketSource, SystemGhRunner, load_tickets_config};
use crate::ghostty_backend::run_ghostty_debug_benchmark_suite;
use crate::hang_detector;
use crate::lid_sleep::{
    EngageOutcome, LID_SLEEP_APPROVAL_DEDUPE_KEY, LID_SLEEP_MARKER_FILE_NAME,
    LID_SLEEP_MIN_BATTERY_PERCENT, LID_SLEEP_WATCHDOG_GRACE, LidSleepAction, LidSleepInputs,
    LidSleepState, LiveSleepOverride, SleepOverride, count_live_local_sessions,
    engage_lid_sleep_override, reconcile_lid_sleep, recover_stale_lid_sleep_marker,
    release_lid_sleep_override,
};
use crate::local_pty::LocalPtySessionBackend;
use crate::macos_capture;
use crate::macos_power::{MacOsPowerEnvironmentObserver, probe_macos_power_environment};
use crate::macos_qos::{ThreadQosClass, spawn_future_on_qos_queue, spawn_on_qos_queue};
use crate::macos_window;
use crate::mouse_coalesce::MouseReport;
use crate::owod_client::{ConfigChangedCallback, EchoSuppressor, EcosystemStateCallback};
#[cfg(any(test, feature = "sim-harness"))]
use crate::panels::ArtifactPreviewStatus;
use crate::panels::{
    AddonLifecycleState, AmbientSliverHost, ArtifactHoverPreviewState, ArtifactListProps,
    ArtifactPanelHost, ArtifactPreviewKey, ArtifactPreviewProps, BuddiesSliverState,
    BuddyCharacterPickerState, BuddyCharacterPickerViewport, CenterStageWebViewHost,
    CommandPaletteState, DEFAULT_NEW_FOLDER_NAME, HelperPanelProps, HoverLeaveOutcome,
    PREVIEW_HOVER_DEBOUNCE_MS, PREVIEW_HOVER_LEAVE_GRACE_MS, RightDrawerProps,
    RunbookPopoverViewport, STATUS_BAR_HEIGHT_PX, SessionDragReorderState,
    SessionSectionCollapseState, SidebarContextMenuTarget, SidebarDragSource, SidebarDropTarget,
    SidebarItemSpan, SpeakFilterTab, SystemMonitorState, TerminalPane, TerminalPaneRenderProps,
    TerminalPaneRole, TicketsPanelState, TranscriptsPanelState, active_builtin_icon_for_session,
    apply_buddy_picker_sprite, artifact_row_subtitle, compute_artifact_preview_layout,
    count_sidebar_sessions, detect_completed_tickets, detect_installed_agents,
    drag_autoscroll_tick, drop_slot_to_target_index, error_should_offer_configure_hosts,
    filter_valid_artifacts, project_panel_tickets_status_bar, render_ambient_sliver,
    render_buddy_character_picker, render_center_stage_webview_panel, render_command_palette,
    render_debug_hud_left_overlay, render_debug_hud_right_overlay, render_right_drawer,
    render_runbook_step_popover, render_sidebar_panel, render_status_bar, render_toast_overlay,
    sanitize_lifecycle_error_output, select_buddy_picker_custom_tab,
    select_buddy_picker_local_pack, select_buddy_picker_pack,
    toggle_buddy_character_picker_with_local_pack, uses_link_card_preview,
};
#[cfg(test)]
use crate::panels::{DRAG_AUTOSCROLL_INTERVAL, DragAutoscrollTick, viewport_moved_without_wheel};
use crate::panels::{DragAutoscroll, DragAutoscrollTick as PaneDragAutoscrollTick};
use crate::persistence_worker::PersistenceWorker;
use crate::predictive_echo::{PredictionGate, PredictiveEcho};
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
use crate::sidebar_rename::{InlineSidebarRename, InlineSidebarRenameOutcome, SidebarRenameTarget};
#[cfg(any(test, feature = "sim-harness"))]
use crate::sim_fixture::{BuiltSimRuntime, SimFixture, SimTempArtifactDir};
use crate::system_metrics::{
    AgentProbeTarget, DailyAuditProbeResult, FullRefreshMetricsResult, MetricsHostTarget,
    ProviderQuotaResult, collect_daily_audit_status_for_host,
    collect_full_refresh_metrics_for_host, collect_metrics_for_host_with_override,
    collect_provider_usage_and_agent_context_for_host,
    collect_status_bar_metrics_for_host_and_agent, current_epoch_secs,
    invalidate_all_agy_usage_caches, local_today_ymd, local_usage_cache_file_present,
    read_local_agent_context_and_codex_quota, read_local_claude_transcript_tail,
};
use crate::terminal_bridge::TerminalBridgeController;
use crate::terminal_canvas::{
    ShapedRowCache, TerminalContextMenuState, TerminalRenderConfig, clamp_menu_origin,
    estimate_terminal_context_menu_height, measure_cell_width_with_config,
    resolve_anchored_copy_text, resolve_cmd_shift_c_copy_text,
};
#[cfg(test)]
use crate::terminal_canvas::{TerminalSelectionState, wheel_scroll_lines};
use crate::theme::{
    ResizeDividerMouseDownOutcome, RightPanelResizeState, SIDEBAR_CONTEXT_MENU_WIDTH_PX,
    sidebar_width_px,
};
use crate::wakeup::{WakeupSignal, wakeup_channel};
use crate::worktree_dispatch::{
    DispatchSpawnCommand, build_agent_spawn_command, build_dispatch_spawn_command,
    discover_git_repo_from_dir, discover_remote_git_repo_from_dir, prepare_worktree_for_host,
};
use crate::{
    LaunchOptions, OpenSettings, ResetLayout, ToggleCommandPalette, ToggleSystemMonitor,
    ToggleTicketsKanban,
};
#[cfg(any(test, feature = "sim-harness"))]
use owo_mux_core::{SpeakSnippet, SpeakStatus, SpeakTranscriptSummary};
use owo_mux_core::{
    claude_telemetry_session_path, clear_claude_hook_telemetry_dir_in_home,
    enable_status_line_in_settings_file, has_markdown_structure,
    load_claude_hook_telemetry_from_home, remove_claude_hook_telemetry_from_home,
    resolve_harness_status_line_script, selection_to_markdown,
};

mod addons_speak;
mod ambient_theme;
mod artifacts;
mod command_palette;
mod control;
mod power;
mod sessions;
mod sidebar;
mod sim;
mod startup;
mod status_bar;
mod terminal_input;
mod terminal_surface;
#[cfg(test)]
mod tests;
mod tickets;
mod webviews;

pub(crate) use self::sidebar::CloseHoldTarget;
#[cfg(any(test, feature = "sim-harness"))]
pub use self::sim::SimArtifactPreviewState;
pub(crate) use self::terminal_input::to_key_modifiers;
pub(crate) use self::terminal_surface::should_blink_terminal_cursor;

use self::addons_speak::*;
use self::ambient_theme::*;
#[cfg(test)]
use self::artifacts::*;
#[cfg(test)]
use self::command_palette::*;
use self::control::*;
use self::power::*;
use self::sessions::*;
use self::sidebar::*;
use self::startup::*;
use self::status_bar::*;
#[cfg(test)]
use self::terminal_input::*;
use self::terminal_surface::*;
#[cfg(test)]
use self::tickets::*;

/// Maximum idle sleep between `UiHeartbeat` refreshes (0.5 Hz, well inside `health`'s 5 s stall threshold).
const UI_HEARTBEAT_IDLE_INTERVAL_MS: u64 = 2_000;

/// Fallback poll interval in milliseconds used only if macOS event-driven power/display notification registration fails (`PROG-051`).
const POWER_ENV_FALLBACK_POLL_INTERVAL_MS: u64 = 5_000;

/// Minimum interval between periodic structured-context refreshes for an unfocused local agent Session.
const UNFOCUSED_AGENT_CONTEXT_REFRESH_INTERVAL: Duration = Duration::from_secs(30);

/// Maximum unfocused local agent Sessions probed per Utility-QoS status-bar tick to keep idle CPU ~0%.
const UNFOCUSED_AGENT_CONTEXT_MAX_PER_TICK: usize = 4;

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
pub(crate) const INITIAL_CELL_WIDTH_PX: u32 = 8;

/// Initial fallback cell height in pixels before CoreText measures the font.
const INITIAL_CELL_HEIGHT_PX: u32 = 19;

/// Half-period in milliseconds for optional terminal cursor blinking (~530 ms standard macOS caret cadence).
pub(crate) const CURSOR_BLINK_HALF_PERIOD_MS: u64 = 530;

/// Maximum logical width in pixels for the floating bottom-left `Cmd`-hovered URL preview chip.
pub(crate) const TERMINAL_LINK_PREVIEW_MAX_WIDTH_PX: f32 = 520.0;

/// Maximum mouse wheel button reports (`64`/`65`) taken from one wheel event to prevent PTY flooding during fast
/// trackpad flicks; `mouse_reports` may sum several events' notches into one write.
pub(crate) const MAX_MOUSE_WHEEL_STEPS_PER_EVENT: usize = 20;

/// Starting counter for numbered Session labels spawned after the initial Session.
const INITIAL_SESSION_LABEL_NUMBER: u64 = 2;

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

/// Brief delay between bracketed paste and Enter (`\r`) during coordinated prompt injection so TUI harnesses flush paste buffers before submitting (`PROG-051`).
const COORDINATED_DISPATCH_SUBMIT_DELAY: Duration = Duration::from_millis(50);

/// Delay before re-probing `$OWO_HOME/audits/` after clicking the Daily Audit nudge button (`PROG-051`).
const DAILY_AUDIT_POST_NUDGE_REPROBE_DELAY: Duration = Duration::from_secs(30);

/// Extra top inset in logical pixels above the terminal surface while the 56 px ambient bar is visible so row 0 stays crisp beneath the downward drop shadow.
pub(crate) const AMBIENT_TERMINAL_TOP_INSET_PX: f32 = 4.0;

/// Default logical X coordinate used to anchor the runbook step-progress popover when opened programmatically via `ctl ui runbook-popover` (`PROG-051`).
const DEFAULT_RUNBOOK_POPOVER_ANCHOR_X_PX: f32 = 960.0;

/// Default logical Y coordinate used to anchor the runbook step-progress popover when opened programmatically via `ctl ui runbook-popover` (`PROG-051`).
const DEFAULT_RUNBOOK_POPOVER_ANCHOR_Y_PX: f32 = 220.0;

/// Periodic liveness check cadence (ms) active strictly while at least one adopted PTY Session tracks an external app PID (0 Hz when none exist).
const ADOPTED_EXTERNAL_PID_CHECK_INTERVAL_MS: u64 = 1_000;

/// Active `CockpitRuntime` parameterized by zero-cost compile-time adapter enums (`PROG-045`).
type AppRuntime = CockpitRuntime<AppSessionBackend, AppTerminalBackend>;

/// Bitmask targeting independent `AnyView::cached` panel entities for isolated GPUI repaints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct PanelDirtyMask(u8);

impl PanelDirtyMask {
    /// No panel or shell chrome repaint required.
    pub(crate) const NONE: Self = Self(0);
    /// Invalidates the cached Left Sidebar Panel (`SidebarPanelView`).
    pub(crate) const SIDEBAR: Self = Self(1 << 0);
    /// Invalidates the cached Center Terminal Panel (`TerminalPanelView`).
    pub(crate) const TERMINAL: Self = Self(1 << 1);
    /// Invalidates the cached top Ambient Sliver (`AmbientPanelView`).
    pub(crate) const AMBIENT: Self = Self(1 << 2);
    /// Invalidates the cached Unified Right Drawer (`RightDrawerPanelView`).
    pub(crate) const RIGHT_DRAWER: Self = Self(1 << 3);
    /// Invalidates the cached Bottom Status Bar (`StatusBarPanelView`).
    pub(crate) const STATUS_BAR: Self = Self(1 << 4);
    /// Invalidates top-level `CockpitShell` overlays (toasts, modals, popovers) without fanning out to clean sibling panels.
    pub(crate) const SHELL_CHROME: Self = Self(1 << 5);

    /// Returns `true` when no bits are set.
    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` when every bit in `other` is set in `self`.
    pub(crate) const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns the bitwise union of `self` and `other`.
    pub(crate) const fn union(self, other: Self) -> Self {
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
    /// 20 Hz Bottom Status Bar breathing frame advanced (visible overdue Daily Audit button).
    status_bar_breathing_tick_changed: bool,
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
    /// Local Artifact hot-reload revision or error updated.
    artifact_reload_changed: bool,
    /// Visible docked OwO Helper PTY received output or exited/errored.
    helper_terminal_dirty: bool,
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
    if inputs.status_bar_breathing_tick_changed {
        mask = mask.union(PanelDirtyMask::STATUS_BAR);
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
    }
    if inputs.artifact_reload_changed || inputs.helper_terminal_dirty {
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shell) = self.shell.upgrade() else {
            return div().into_any_element();
        };
        shell.update(cx, |shell, shell_cx| {
            shell.sync_terminal_drop_bridge_acceptance(shell_cx);
            shell.render_terminal_panel(shell_cx).into_any_element()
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
            shell.sync_terminal_drop_bridge_acceptance(shell_cx);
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

/// Top-level GPUI desktop shell for OwO Mux.
///
/// Hosts the canonical Panel layout:
/// 1. Left Sidebar Panel (Hosts, Sessions with inline animated Buddies, and footer controls)
/// 2. Full-height Center interactive raw Terminal Panel
/// 3. Collapsible Unified Right Drawer with `Tickets | Artifacts` tab switcher
pub struct CockpitShell {
    /// Core multi-host session and terminal runtime behind compile-time adapter enums (`PROG-045`).
    pub(crate) runtime: AppRuntime,
    /// Inline Sidebar Buddy animation controller, sprite atlas, and frame-signature polling cache.
    buddies: BuddiesSliverState,
    /// Tracks macOS window activation so background Buddy polling pauses when unfocused.
    pub(crate) window_is_active: bool,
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
    /// Battery lid-close sleep override (`pmset disablesleep`) driven by Keep Alive (`#351`).
    lid_sleep: LidSleepWiring,
    status_line_offer: StatusLineOffer,
    /// Cached Left Sidebar child view entity (`AnyView::cached`).
    sidebar_view: Entity<SidebarPanelView>,
    /// Cached Center Terminal child view entity (`AnyView::cached`).
    terminal_view: Entity<TerminalPanelView>,
    /// Unified Center Stage interactive terminal pane entity (`#618`).
    center_terminal_pane: Entity<TerminalPane>,
    /// Unified Docked `OwO Helper` interactive terminal pane entity (`#618`).
    helper_terminal_pane: Entity<TerminalPane>,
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
    /// GPUI focus handle kept on the shell root so global shortcuts route reliably when no terminal pane is focused.
    focus_handle: FocusHandle,
    /// Cached `(scale_factor_bits, font_size_bits, font_family_hash, measured_cell_width)` avoiding per-frame CoreText `"M"` shaping.
    cached_cell_width: Option<(u32, u32, u64, Pixels)>,
    /// Monotonic millisecond deadline of the next 20 Hz Sidebar breathing tick, or `None` when idle (`0 Hz`).
    sidebar_breathing_next_ms: Option<u64>,
    /// Monotonic millisecond deadline of the next 20 Hz Bottom Status Bar Daily Audit breathing tick, or `None` when idle (`0 Hz`).
    status_bar_breathing_next_ms: Option<u64>,
    /// `true` while `mouse_hide_while_typing` has hidden the pointer over the terminal surface until the next mouse move.
    mouse_hidden_while_typing: bool,
    /// `true` while the previous frame preserved a native `WKWebView` OS cursor via `set_window_cursor_style`, so the first GPUI `MouseMoveEvent` after leaving the WebView triggers a refresh.
    webview_cursor_preserved: bool,
    /// Dimmed typed characters awaiting a slow remote echo (`terminal.predictive_echo`).
    pub(crate) predictive_echo: PredictiveEcho,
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
    /// Background pasteboard writer for copy-on-select and OSC 52, flushed before every in-cockpit paste read.
    clipboard_writer: ClipboardWriter,
    /// Optional fail-closed OwO Terminal S1-Audio hardware state bridge (`None` when `[terminal_bridge].enabled = false`).
    terminal_bridge: Option<TerminalBridgeController>,
    /// Fingerprint of all live Session titles and working directories for debounced `sessions.json` saves.
    last_sessions_cwd_hash: u64,
    /// Monotonic timestamp when a title or working-directory change first dirtied persisted session state.
    sessions_cwd_dirty_since_ms: Option<u64>,
    /// Monotonic counter appended to default labels of newly spawned Sessions (`#2`, `#3`, ...).
    next_session_label_number: u64,
    /// Docked WKWebView Artifact Panel host managing local HTML/WASM serving and hot-reload.
    artifact_panel: ArtifactPanelHost,
    /// Pooled Center Stage native `WKWebView` host rendering `owo-ui://` over `0600` `AF_UNIX` and scoped local HTML artifacts (`#298`).
    center_webview: CenterStageWebViewHost,
    /// Cached passive local detection flag for the `owo` CLI binary (trusted paths only, never `$PATH`).
    owo_cli_installed: bool,
    /// Declarative `[mux.apps.<id>]` external desktop app launchers loaded from `~/.config/owo/mux.toml`.
    configured_apps: Vec<ConfiguredMuxApp>,
    /// Isolated loopback `ArtifactServer` host serving local HTML files to the offscreen hover-preview snapshotter (`#236`, `#252`).
    artifact_preview_host: ArtifactPanelHost,
    /// Reusable offscreen `1440×900` macOS `WKWebView` desktop snapshotter initialized lazily on first hover (`#252`).
    artifact_snapshotter: OffscreenArtifactSnapshotter,
    /// Bounded 24-entry LRU cache of captured `1440×900` desktop thumbnail `RenderImage`s keyed by `(target, revision)` (`#252`).
    artifact_snapshot_cache: ArtifactSnapshotCache,
    /// Debounced hover-preview state machine tracking hovered row, grace timers, and async preview loads (`#236`, `#252`).
    artifact_hover_preview: ArtifactHoverPreviewState,
    /// Per-Session collapsible section state for Global Context Artifacts (`#513`).
    artifact_section_collapse: SessionSectionCollapseState,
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
    pub(crate) app_settings: AppSettings,
    /// Modular local custom asset registry (`~/Library/Application Support/owo-mux/assets/`).
    assets: AssetRegistry,
    /// Active saved custom palette slug overriding `theme_preset`, persisted in `assets/selections.json`.
    custom_palette_id: Option<String>,
    /// Pre-decoded animated multi-state custom Buddy characters keyed by asset slug.
    custom_buddy_characters: BTreeMap<String, Arc<CustomBuddyCharacter>>,
    /// Pre-decoded visible local Buddy sprite packs loaded from `assets/packs/`.
    local_buddy_packs: Vec<Arc<LocalBuddyPack>>,
    /// Counts started pack reloads so only the latest one's result is applied.
    pack_reload_generation: u64,
    /// Lazily initialized `0o700` temp cache retaining remote SSH-pulled HTML files until app quit (`Drop`/`cleanup`).
    remote_artifact_cache: Option<Arc<RemoteArtifactCache>>,
    /// Session-scoped index of already-pulled remote artifacts keyed by normalized `RemoteArtifactRequest` for instant hover previews (`#236`).
    cached_remote_artifacts: HashMap<RemoteArtifactRequest, FetchedRemoteArtifact>,
    /// Monotonic generation tracker suppressing stale async remote SSH Artifact pulls.
    remote_artifact_fetch: RemoteArtifactFetchTracker,
    /// In-flight artifact share keys guarded against duplicate concurrent Gist uploads (`#459`).
    in_flight_artifact_shares: HashSet<String>,
    /// Unified user-resized width override and active drag session for the right drawer.
    right_drawer_resize: RightPanelResizeState,
    /// Latest top-level runtime or startup error mirrored in `get_state` and surfaced via Error toasts.
    pub(crate) last_error: Option<String>,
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
    /// `true` during the minimum visible refresh pulse after clicking Refresh on the Artifacts empty state (`#598`).
    artifacts_refreshing: bool,
    /// Owned timer task clearing `artifacts_refreshing` after the minimum visible refresh pulse (`#598`).
    artifacts_refresh_pulse_task: Option<Task<()>>,
    /// Parsed `[[hosts]]` SSH configs indexed by `HostId` for remote git probes and worktree dispatch.
    remote_host_configs: HashMap<HostId, RemoteHostConfig>,
    /// Last observed `(active_session_id, host_id, normalized_cwd)` used to short-circuit redundant repo syncs.
    last_active_session_cwd: Option<(SessionId, HostId, Option<String>)>,
    /// Currently active named `ThemePreset` (`Midnight`, `Dusk`, etc.) exposed to MCP customization.
    theme_preset: ThemePreset,
    /// Resolved RGB hex palette derived from `theme_preset` plus any MCP color overrides.
    pub(crate) theme_colors: ThemeColors,
    /// Custom Rust -> WASM visualization Panels registered via MCP `register_wasm_panel`, keyed by id.
    registered_wasm_panels: BTreeMap<String, RegisteredWasmPanel>,
    /// Identifier of the registered WASM Panel currently loaded in the Artifact Panel, if any.
    active_wasm_panel_id: Option<String>,
    /// Selected non-tab Context Drawer tile (`Helper` or `Wasm`), or `None` when a `RightDrawerTab` is active.
    active_context_override: Option<ContextPluginId>,
    /// Tickets currently undergoing background worktree creation to block duplicate concurrent dispatches.
    in_flight_dispatches: HashSet<TicketId>,
    /// Active Sessions with a coordinated Ticket dispatch paste awaiting its delayed `\r` submit.
    #[expect(
        dead_code,
        reason = "Retained intact while Tickets UI Dispatch buttons are removed (#174)"
    )]
    in_flight_coordinated_dispatches: HashSet<SessionId>,
    /// Active Sessions with a Daily Audit nudge paste awaiting its delayed `\r` submit (deduplicates clicks).
    in_flight_audit_nudges: HashSet<SessionId>,
    /// Cached per-`(HostId, repo)` Daily Audit probe results powering the breathing Bottom Status Bar button.
    daily_audit_by_key: HashMap<DailyAuditCacheKey, CachedDailyAuditStatus>,
    /// Keys currently undergoing an E-core Daily Audit probe to prevent overlapping local/SSH reads.
    daily_audit_in_flight: HashSet<DailyAuditCacheKey>,
    /// Owned one-shot delayed task re-probing `$OWO_HOME/audits/` after a Daily Audit nudge click.
    daily_audit_reprobe_task: Option<Task<()>>,
    /// Monotonic sequence counter generating unique remote staging directory identifiers per drop.
    next_file_drop_sequence: u64,
    /// Active background remote file-drop transfers keyed by drop sequence -> Host label for the floating status overlay.
    in_flight_remote_drops: BTreeMap<u64, String>,
    /// `true` while a non-Finder AppKit drag (screenshot, `public.file-url`, promised file) hovers the terminal panel.
    native_drag_hover_target: Option<macos_window::TerminalDropTarget>,
    /// Shared zero-polling bridge receiving modern macOS `NSDraggingDestination` events from `macos_window`.
    pub(crate) terminal_drop_bridge: Arc<macos_window::TerminalDropBridge>,
    /// Live macOS `NSWindow` drag-and-drop bridge registration removed cleanly on drop.
    _terminal_drop_observer: Option<macos_window::TerminalDropObserver>,
    /// Defers `focus_center_terminal(window, cx)` to the next `render` pass when an MCP command focuses a Session without a `Window` handle.
    pending_terminal_focus: bool,
    /// Defers `focus_docked_helper_pane(window, cx)` to the next `render` pass when a native file drop targets the docked Helper without a `Window` handle.
    pending_helper_focus: bool,
    /// Handle to the shell's GPUI window used to bring OwO Mux to the macOS foreground on demand.
    window_handle: AnyWindowHandle,
    /// CoreGraphics `CGWindowID` (`NSWindow.windowNumber`) for this main cockpit window on macOS.
    main_window_id: Option<u32>,
    /// Shared lock-free UI loop heartbeat updated on wakeups and deadline ticks so `control.sock` health probes never block on GPUI.
    ui_heartbeat: Arc<UiHeartbeat>,
    /// Receiving end of control commands forwarded from `UnixControlListener`.
    control_rx: Option<mpsc::Receiver<PendingControlRequest>>,
    /// Owned `0o600` Unix control socket listener; dropped on shutdown to stop accepting and unlink `control.sock`.
    _control_listener: Option<UnixControlListener>,
    /// Shared `(file, blake3)` echo suppressor coordinated across local writes, `owod`, and `kqueue`.
    echo_suppressor: Arc<Mutex<EchoSuppressor>>,
    /// Receiving end of non-echo `owo.toml` / `mux.toml` reload notifications.
    config_reload_rx: Option<mpsc::Receiver<ConfigReloadEvent>>,
    /// Receiving end of live open-world `owod` `state.watch` / `state.delta` ecosystem badge updates.
    ecosystem_state_rx: Option<mpsc::Receiver<Vec<EcosystemStatusBadge>>>,
    /// Cached live sibling OwO product badges rendered generically in sidebar and status bar.
    ecosystem_badges: Vec<EcosystemStatusBadge>,
    /// Last `MuxLiveStateSnapshot` handed to `owod` `state.publish`, avoiding hot-path JSON/lock work on unchanged ticks.
    last_owod_live_state: Option<MuxLiveStateSnapshot>,
    /// Owned Pillar 1 `QOS_CLASS_UTILITY` `kqueue` (`EVFILT_VNODE`) watcher on `~/.config/owo/`.
    _config_watcher: Option<ConfigDirWatcher>,
    /// Shared set of active OwO Helper `SessionId`s read by `control.sock` `LOCAL_PEERPID` ancestry verification.
    helper_session_ids: Arc<Mutex<HashSet<SessionId>>>,
    /// Shared zero-polling stage-rect pub/sub hub backing `stage-rect` and `watch-stage`.
    stage_rect_hub: Arc<macos_window::StageRectHub>,
    /// Live macOS `NSWorkspace` / `NSWindow` notification observers pushing updates to `stage_rect_hub`.
    _stage_workspace_observer: Option<macos_window::StageWorkspaceObserver>,
    /// GPUI window-bounds observer keeping `stage_rect_hub` synced on move/resize/fullscreen transitions.
    _window_bounds_subscription: Option<Subscription>,
    /// Saved normal window frame/chrome while non-native borderless full screen is active.
    borderless_fullscreen: Option<macos_window::BorderlessFullScreenState>,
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
    /// Next monotonic millisecond deadline for checking PID liveness of adopted PTY external apps (`None` when zero exist).
    adopted_pid_check_next_ms: Option<u64>,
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
    /// Canonical Ticket ID selected inside the built-in `owo-mux://kanban` WebView Session, if any.
    selected_kanban_ticket_id: Option<TicketId>,
    /// Active press-and-hold state on a Sidebar Session or Folder `×` button (`#457`, `#529`), present only while held.
    close_button_hold: Option<CloseButtonHoldState>,
    /// Monotonic generation counter invalidating stale `on_next_frame` callbacks for `close_button_hold`.
    close_button_hold_generation: u64,
    /// Last short-click on a Sidebar `×` button, used to detect double-clicks and show the "Hold to close" toast.
    last_close_button_short_click: Option<(CloseHoldTarget, Instant)>,
    /// `true` while the multi-line paste prompt is open; the macOS sheet opens a tick later, so without it a quick double Cmd+V pastes twice.
    paste_confirm_pending: bool,
    /// Live per-Host telemetry state for the built-in `owo-mux://system-monitor` WebView Session.
    system_monitor: Option<SystemMonitorState>,
    /// Background 1 Hz Utility-QoS polling task active strictly while `owo-mux://system-monitor` is visible and focused (0 Hz otherwise).
    system_monitor_poll_task: Option<Task<()>>,
    /// Monotonic generation counter invalidating in-flight System Monitor samples on Host switch, unfocus, or Session close.
    system_monitor_generation: u64,
    /// Per-`(HostId, QuotaProvider)` cached plan usage state powering the Bottom Status Bar without cross-provider bleed.
    status_bar_usage_by_host: BTreeMap<(HostId, QuotaProvider), CachedHostUsage>,
    /// Per-Host latest `SystemMetricsSnapshot` powering Bottom Status Bar CPU/RAM/Disk stats and instant `⌘S` System Monitor opens.
    last_system_metrics_by_host: BTreeMap<HostId, owo_mux_core::SystemMetricsSnapshot>,
    /// Per-Session cached structured agent context (`agy`, `codex`, `claude`, `gemini`) powering Tier-2 fallback telemetry.
    status_bar_agent_context_by_session: HashMap<SessionId, AgentContextSnapshot>,
    /// Per-Session last structured-context probe timestamp used to pace periodic unfocused local refreshes.
    status_bar_agent_context_polled_at: HashMap<SessionId, Instant>,
    /// Per-Session highest applied Claude hook `(seq, lifecycle_seq, context_reset_seq, file_mtime)` (`#484`, `#498`).
    claude_hook_seen_by_session: HashMap<SessionId, ClaudeHookSeenState>,
    /// Last monotonic timestamp in ms when local Claude hook/statusLine files were polled (`#484`).
    last_claude_hook_poll_ms: u64,
    /// Background Utility-QoS refresh task active while window is active and status bar or unfocused local agents need polling (0 Hz when window inactive).
    status_bar_usage_poll_task: Option<Task<()>>,
    /// Host identifier currently targeted by `status_bar_usage_poll_task`, if running.
    status_bar_usage_poll_host_id: Option<HostId>,
    /// Quota provider namespace currently targeted by `status_bar_usage_poll_task`, if running.
    status_bar_usage_poll_provider: Option<QuotaProvider>,
    /// Active Session identifier currently targeted by `status_bar_usage_poll_task`, ensuring instant per-pane re-probes on tab switch.
    status_bar_usage_poll_session_id: Option<SessionId>,
    /// Monotonic generation counter invalidating stale Bottom Status Bar usage refreshes on Host switch, hide, or blur.
    status_bar_usage_poll_generation: u64,
    /// Owned one-shot background Utility-QoS task running immediate `⌘R` metrics, plan usage, and `agy` transcript probes.
    manual_refresh_task: Option<Task<()>>,
    /// Monotonic generation counter superseding overlapping `⌘R` full-refresh background probes.
    manual_refresh_generation: u64,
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
    /// External-app activation calls recorded in `sim_mode` so headless GPUI tests verify deferral without raising OS apps.
    #[cfg(any(test, feature = "sim-harness"))]
    sim_activated_external_app_sessions: Vec<SessionId>,
    /// Count of `SidebarPanelView::render` invocations in `sim_mode` so headless GPUI tests verify `AnyView::cached` repaints.
    #[cfg(any(test, feature = "sim-harness"))]
    sim_sidebar_render_count: usize,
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
    /// Monotonic millisecond timestamp of the last background `OwO Speak.app` launch attempt (5 s cooldown).
    speak_last_launch_ms: Option<u64>,
    /// Owned one-shot delayed task re-polling `OwO Speak` `control.sock` after launching `OwO Speak.app`.
    speak_launch_repoll_task: Option<Task<()>>,
    /// Whether the Minecraft F3-style live performance HUD overlay is currently visible (strictly gated by `debug_mode`).
    debug_hud_open: bool,
    /// Fixed-size rolling `120`-frame timing ring buffer (zero per-frame heap allocation; only sampled while HUD is visible).
    debug_frame_timings: FrameTimingRingBuffer,
    /// Rolling 1-second PTY throughput and last VT parse duration tracker (only updated while HUD is visible).
    debug_pty_tracker: PtyThroughputTracker,
    /// Next 4 Hz HUD refresh deadline in monotonic milliseconds, or `None` (`0 Hz`) whenever Debug Mode or HUD is inactive.
    debug_hud_next_refresh_ms: Option<u64>,
    /// Latest completed 4-workload in-app benchmark suite report rendered inside the F3 HUD.
    debug_benchmark_report: Option<DebugBenchmarkSuiteReport>,
    /// `true` while an asynchronous in-app benchmark run is currently executing.
    debug_benchmark_running: bool,
    /// Owned background task executing `run_ghostty_debug_benchmark_suite()` off the GPUI UI thread.
    debug_benchmark_task: Option<Task<()>>,
    /// Monotonic generation counter invalidating in-flight benchmark completions if Debug Mode turns off.
    debug_benchmark_generation: u64,
    /// Optional simulated remote latency in milliseconds injected by `owo-mux-smoke` (`PROG-045`).
    #[cfg(any(test, feature = "sim-harness"))]
    debug_sim_remote_latency_ms: Option<u32>,
}

/// Raw recent lines sampled per Session before blank/chrome filtering and deduplication (2x the per-Session cap ensures dense output still fills the cap) (`PROG-051`).
const RAW_TERMINAL_SNAPSHOT_LINES_PER_SESSION: usize = MAX_TERMINAL_SNAPSHOT_LINES_PER_SESSION * 2;

impl CockpitShell {
    /// Notifies all 5 cached child panel entities and both unified terminal panes without re-notifying `CockpitShell`.
    fn notify_all_cached_panels(&self, cx: &mut Context<Self>) {
        self.sidebar_view.update(cx, |_, cx| cx.notify());
        self.terminal_view.update(cx, |_, cx| cx.notify());
        self.center_terminal_pane.update(cx, |_, cx| cx.notify());
        self.helper_terminal_pane.update(cx, |_, cx| cx.notify());
        self.ambient_view.update(cx, |_, cx| cx.notify());
        self.right_drawer_view.update(cx, |_, cx| cx.notify());
        self.status_bar_view.update(cx, |_, cx| cx.notify());
    }

    /// Notifies strictly the cached child panel entities (and optionally `CockpitShell` overlays) named in `mask`.
    pub(crate) fn notify_panels(&mut self, mask: PanelDirtyMask, cx: &mut Context<Self>) {
        if mask.is_empty() {
            return;
        }
        if mask.contains(PanelDirtyMask::SIDEBAR) {
            self.sidebar_view.update(cx, |_, cx| cx.notify());
        }
        if mask.contains(PanelDirtyMask::TERMINAL) {
            self.terminal_view.update(cx, |_, cx| cx.notify());
            self.center_terminal_pane.update(cx, |_, cx| cx.notify());
        }
        if mask.contains(PanelDirtyMask::AMBIENT) {
            self.ambient_view.update(cx, |_, cx| cx.notify());
        }
        if mask.contains(PanelDirtyMask::RIGHT_DRAWER) {
            self.right_drawer_view.update(cx, |_, cx| cx.notify());
            self.helper_terminal_pane.update(cx, |_, cx| cx.notify());
        }
        if mask.contains(PanelDirtyMask::STATUS_BAR) {
            self.status_bar_view.update(cx, |_, cx| cx.notify());
        }
        if mask.contains(PanelDirtyMask::SHELL_CHROME) {
            self.pending_scoped_shell_notify = true;
            cx.notify();
        }
        if mask.contains(PanelDirtyMask::SIDEBAR) || mask.contains(PanelDirtyMask::SHELL_CHROME) {
            self.push_built_in_webview_snapshot_if_active(false);
        }
    }

    /// Pumps runtime/remote events, debounced session saves, OSC 52 clipboard writes, and active repo sync, returning the minimal `PanelDirtyMask` (`RULE-027`).
    fn pump_runtime_and_side_effects(
        &mut self,
        now_ms: u64,
        cx: &mut Context<Self>,
    ) -> PanelDirtyMask {
        let mut inputs = FrameDirtyInputs {
            tickets_modal_visible: is_built_in_surface_active(
                self.runtime.controller(),
                MuxBuiltInSurface::Kanban,
            ),
            ..Default::default()
        };
        if self.runtime.is_active_artifact_viewport_scan_due(now_ms) {
            self.invalidate_pane_snapshot(TerminalPaneRole::Center, cx);
        }
        match self.poll_and_adopt_remote_events(now_ms) {
            Ok(outcome) => {
                if self.app_settings.debug_mode
                    && self.debug_hud_open
                    && outcome.pty_bytes_processed > 0
                {
                    self.debug_pty_tracker.record_chunk(
                        outcome.pty_bytes_processed,
                        outcome.last_vt_parse_us,
                        now_ms,
                    );
                }
                if outcome.active_terminal_dirty {
                    self.mark_pane_snapshot_dirty(TerminalPaneRole::Center, cx);
                    inputs.active_terminal_dirty = true;
                }
                if outcome.helper_terminal_dirty {
                    self.mark_pane_snapshot_dirty(TerminalPaneRole::Helper, cx);
                    if self.is_docked_helper_visible() {
                        inputs.helper_terminal_dirty = true;
                    }
                }
                if outcome.chrome_dirty {
                    inputs.chrome_dirty = true;
                }
                if outcome.needs_ui_repaint() {
                    self.check_sessions_cwd_dirty(now_ms);
                }
            }
            Err(err) => {
                let err_message = err.to_string();
                let active_session_id = self.runtime.controller().active_session_id();
                let active_host_id = active_session_id
                    .and_then(|id| self.runtime.controller().session(id))
                    .map(|session| session.host_id.as_str().to_string());
                owo_mux_core::log_session_error(
                    "pump_runtime_and_side_effects",
                    active_session_id,
                    active_host_id.as_deref(),
                    &err_message,
                );
                self.mark_pane_snapshot_dirty(TerminalPaneRole::Center, cx);
                self.last_error = Some(err_message);
                inputs.error_changed = true;
                self.check_sessions_cwd_dirty(now_ms);
            }
        }

        self.flush_debounced_sessions_if_due(now_ms);

        if let Some(clipboard_text) = self.runtime.take_pending_clipboard_write() {
            self.clipboard_writer.write(clipboard_text);
        }

        if self.sync_active_session_repo_if_cwd_changed(cx) {
            inputs.repo_sync_changed = true;
        } else if inputs.chrome_dirty && self.status_bar_usage_poll_target_changed() {
            self.sync_status_bar_usage_poll_task(cx);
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
        self.reconcile_lid_sleep_override(cx);
        self.offer_status_line(cx);
        self.reschedule_deadline_timer_if_sooner(cx);
        if !dirty_mask.is_empty() {
            self.notify_panels(dirty_mask, cx);
            true
        } else {
            false
        }
    }

    /// Computes the earliest upcoming monotonic millisecond deadline for Buddy frames, ambient bar frames, sidebar breathing, runtime timers, debounced saves, power probes, Tickets status/auto-refresh, cursor blink, or idle heartbeat.
    fn compute_next_deadline_ms(&self, now_ms: u64, cx: &App) -> u64 {
        let buddy_deadline = self.buddies.next_frame_deadline_ms_with_kanban(
            self.runtime.controller(),
            self.window_is_active,
            self.buddy_picker.as_ref(),
            false,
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
            let sidebar_deadline = if right_drawer_hidden || any_attention {
                self.sidebar_breathing_next_ms.or_else(|| {
                    sidebar_breathing_next_deadline_ms(now_ms, right_drawer_hidden, any_attention)
                })
            } else {
                None
            };
            let status_bar_deadline = if self.is_status_bar_audit_pill_visible() {
                self.status_bar_breathing_next_ms
                    .or_else(|| status_bar_breathing_next_deadline_ms(now_ms, true))
            } else {
                None
            };
            let audit_refresh_deadline =
                if !self.sim_mode && self.app_settings.status_bar.allows_audit_button() {
                    self.active_daily_audit_target()
                        .and_then(|(_, _, _, key)| self.daily_audit_by_key.get(&key))
                        .map(|cached| {
                            cached
                                .fetched_at_ms
                                .saturating_add(DAILY_AUDIT_REFRESH_INTERVAL_MS)
                        })
                } else {
                    None
                };
            [
                sidebar_deadline,
                status_bar_deadline,
                audit_refresh_deadline,
            ]
            .into_iter()
            .flatten()
            .fold(with_speak, u64::min)
        } else {
            with_speak
        };
        let with_cursor_blink = self
            .next_cursor_blink_deadline_ms(now_ms, cx)
            .map_or(with_breathing, |blink_deadline| {
                with_breathing.min(blink_deadline)
            });
        let with_adopted_pid = if self.has_pid_tracked_adopted_session() {
            let pid_deadline = self
                .adopted_pid_check_next_ms
                .unwrap_or_else(|| now_ms.saturating_add(ADOPTED_EXTERNAL_PID_CHECK_INTERVAL_MS));
            with_cursor_blink.min(pid_deadline)
        } else {
            with_cursor_blink
        };
        let with_predictive_echo = self
            .predictive_echo
            .deadline_ms()
            .map_or(with_adopted_pid, |deadline| with_adopted_pid.min(deadline));
        match debug_hud_next_deadline_ms(
            self.app_settings.debug_mode,
            self.debug_hud_open,
            self.window_is_active,
            DEBUG_HUD_REFRESH_INTERVAL_MS,
            now_ms,
        ) {
            Some(fallback_deadline) => {
                let hud_deadline = self.debug_hud_next_refresh_ms.unwrap_or(fallback_deadline);
                with_predictive_echo.min(hud_deadline)
            }
            None => with_predictive_echo,
        }
    }

    /// Mirrors aggregated cockpit session state to `owod` `StateTable` (`state.publish`) and the
    /// optional OwO Terminal hardware bridge (no-op when standalone/disabled).
    fn sync_terminal_bridge(&mut self, now_ms: u64) {
        self.sync_owod_live_state(now_ms);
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

    /// Projects current `CockpitController` state and publishes it to `owod` `StateTable` when changed.
    fn sync_owod_live_state(&mut self, now_ms: u64) {
        if !self
            ._control_listener
            .as_ref()
            .is_some_and(UnixControlListener::has_owod_client)
        {
            return;
        }
        let active_phase = Some(self.runtime.active_session_running_phase(now_ms));
        let snapshot = project_mux_live_state_with_context(
            self.runtime.controller(),
            active_phase,
            false,
            false,
        );
        if self.last_owod_live_state.as_ref() == Some(&snapshot) {
            return;
        }
        self.last_owod_live_state = Some(snapshot.clone());
        if let Some(listener) = self._control_listener.as_ref() {
            listener.publish_mux_state(&snapshot);
        }
    }

    /// Re-arms `deadline_timer_task` only when a newly active timer deadline precedes the currently scheduled wakeup.
    pub(crate) fn reschedule_deadline_timer_if_sooner(&mut self, cx: &mut Context<Self>) {
        let now_ms = self.elapsed_ms();
        let desired_deadline = self.compute_next_deadline_ms(now_ms, cx);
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
        let desired_deadline = self.compute_next_deadline_ms(now_ms, cx);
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
            buddy_overlay_visible: self.buddy_picker.is_some(),
            tickets_modal_visible: is_built_in_surface_active(
                self.runtime.controller(),
                MuxBuiltInSurface::Kanban,
            ),
            ..Default::default()
        };

        if self.buddies.poll_frame_changed_if_visible_with_kanban(
            self.runtime.controller(),
            self.window_is_active,
            self.buddy_picker.as_ref(),
            false,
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

        let status_bar_breathing_active =
            self.window_is_active && self.is_status_bar_audit_pill_visible();
        if status_bar_breathing_active {
            if self
                .status_bar_breathing_next_ms
                .is_none_or(|deadline| now_ms >= deadline)
            {
                self.status_bar_breathing_next_ms =
                    Some(now_ms.saturating_add(crate::theme::BREATHING_FRAME_INTERVAL_MS));
                tick_inputs.status_bar_breathing_tick_changed = true;
            }
        } else {
            self.status_bar_breathing_next_ms = None;
        }

        self.maybe_refresh_active_daily_audit(false, cx);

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

        dirty_mask =
            dirty_mask.union(self.tick_pane_cursor_blink(TerminalPaneRole::Center, now_ms, cx));
        dirty_mask =
            dirty_mask.union(self.tick_pane_cursor_blink(TerminalPaneRole::Helper, now_ms, cx));

        if self.predictive_echo.expire_due(now_ms) {
            dirty_mask = dirty_mask.union(PanelDirtyMask::TERMINAL);
        }

        if self.has_pid_tracked_adopted_session() {
            match self.adopted_pid_check_next_ms {
                Some(deadline) if now_ms >= deadline => {
                    if self.reconcile_dead_adopted_external_apps(cx) {
                        dirty_mask = dirty_mask.union(
                            PanelDirtyMask::SIDEBAR
                                .union(PanelDirtyMask::TERMINAL)
                                .union(PanelDirtyMask::SHELL_CHROME),
                        );
                    }
                    self.adopted_pid_check_next_ms = self
                        .has_pid_tracked_adopted_session()
                        .then(|| now_ms.saturating_add(ADOPTED_EXTERNAL_PID_CHECK_INTERVAL_MS));
                }
                None => {
                    self.adopted_pid_check_next_ms =
                        Some(now_ms.saturating_add(ADOPTED_EXTERNAL_PID_CHECK_INTERVAL_MS));
                }
                Some(_) => {}
            }
        } else {
            self.adopted_pid_check_next_ms = None;
        }

        if self.app_settings.debug_mode && self.debug_hud_open && self.window_is_active {
            match self.debug_hud_next_refresh_ms {
                Some(deadline) if now_ms >= deadline => {
                    self.debug_hud_next_refresh_ms =
                        Some(now_ms.saturating_add(DEBUG_HUD_REFRESH_INTERVAL_MS));
                    dirty_mask = dirty_mask.union(PanelDirtyMask::SHELL_CHROME);
                }
                None => {
                    self.debug_hud_next_refresh_ms =
                        Some(now_ms.saturating_add(DEBUG_HUD_REFRESH_INTERVAL_MS));
                }
                Some(_) => {}
            }
        } else {
            self.debug_hud_next_refresh_ms = None;
        }

        dirty_mask = dirty_mask.union(route_panel_dirty_mask(tick_inputs));
        if !dirty_mask.is_empty() {
            self.notify_panels(dirty_mask, cx);
        }

        self.reschedule_deadline_timer(cx);
    }

    /// Returns monotonic milliseconds elapsed since shell creation, saturating at `u64::MAX`.
    pub(crate) fn elapsed_ms(&self) -> u64 {
        // Clamp monotonic uptime to u64::MAX (~584 million years) so elapsed timestamps never fail.
        u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Explicitly detaches all local and remote `tmux -C` clients cleanly before app exit so sessions survive restarts.
    pub(crate) fn shutdown_sessions(&mut self) {
        self.runtime
            .session_backend_mut()
            .shutdown_all_tmux_clients();
    }

    /// Tears down the pooled Center Stage `WKWebView` cleanly during application shutdown.
    pub(crate) fn shutdown_center_webview(&mut self) {
        self.center_webview.shutdown();
    }

    /// Explicitly stops the `0o600` control socket listener, wakes stage watchers, restores presentation options, and unlinks `control.sock` before app exit.
    pub(crate) fn shutdown_control_socket(&mut self) {
        self.stage_rect_hub.shutdown();
        self._stage_workspace_observer = None;
        if self.borderless_fullscreen.take().is_some() {
            macos_window::restore_default_presentation_options();
        }
        self.control_rx = None;
        self._control_listener = None;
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
        let focus_handle = if self.has_active_center_terminal_surface() {
            self.center_terminal_pane.read(cx).focus_handle()
        } else {
            self.focus_handle.clone()
        };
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
        self.dismiss_transient_overlays(cx);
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
            self.focus_center_terminal(window, cx);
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

    /// Dismisses transient popovers, context menus, active Sidebar drags, and inline rename state across the cockpit (`RULE-027`).
    fn dismiss_transient_overlays(&mut self, cx: &mut Context<Self>) {
        self.sidebar_rename = None;
        self.sidebar_context_menu = None;
        self.buddy_picker = None;
        self.sidebar_drag = None;
        self.close_button_hold = None;
        let _ = self.dismiss_all_terminal_context_menus(cx);
        self.clear_pane_hovered_link(TerminalPaneRole::Center, false, cx);
        self.clear_pane_hovered_link(TerminalPaneRole::Helper, false, cx);
        self.tickets.dismiss_runbook_popover();
        self.dismiss_artifact_hover_preview_internal();
    }

    /// Immediately closes any open full-window modal overlays (`command_palette`)
    /// and restores native `WKWebView`/ambient occlusion state (`RULE-027`).
    fn close_full_window_modals_immediately(&mut self, cx: &mut Context<Self>) {
        let had_modal = self.has_open_modal_overlay();
        self.command_palette = None;
        self.tickets.dismiss_runbook_popover();
        self.sync_modal_webview_occlusion();
        if had_modal {
            self.reschedule_deadline_timer(cx);
        }
    }

    /// Drains live `owod` `state.watch` / `state.delta` ecosystem badge snapshots onto the UI thread.
    fn drain_ecosystem_state_events(&mut self, cx: &mut Context<Self>) -> bool {
        let mut latest: Option<Vec<EcosystemStatusBadge>> = None;
        if let Some(rx) = &self.ecosystem_state_rx {
            while let Ok(badges) = rx.try_recv() {
                latest = Some(badges);
            }
        }
        let Some(badges) = latest else {
            return false;
        };
        if self.ecosystem_badges == badges {
            return false;
        }
        self.ecosystem_badges = badges;
        self.sidebar_view.update(cx, |_, cx| cx.notify());
        self.status_bar_view.update(cx, |_, cx| cx.notify());
        true
    }

    /// Drains non-echo `owo.toml` / `mux.toml` reload events from `owod` or the standalone `kqueue` watcher.
    fn drain_config_reload_events(&mut self, cx: &mut Context<Self>) -> bool {
        let mut events = Vec::new();
        if let Some(rx) = &self.config_reload_rx {
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
        }
        let mut changed = false;
        for ev in events {
            changed |= self.apply_config_reload_event(&ev, cx);
        }
        changed
    }

    /// Applies one non-echo `owo.toml` or `mux.toml` reload event on the UI thread.
    fn apply_config_reload_event(
        &mut self,
        event: &ConfigReloadEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.sim_mode {
            return false;
        }
        let mut changed = false;
        if (event.file == OWO_SHARED_CONFIG_FILE_NAME || event.file == MUX_CONFIG_FILE_NAME)
            && let Some(config_dir) = default_owo_config_dir()
        {
            let (preset, err) = load_theme_preset_from_config_dir(&config_dir);
            if let Some(err) = err {
                eprintln!(
                    "owo-mux: config hot-reload theme parse warning ({}): {err}",
                    event.file
                );
            }
            if let Some(next_preset) = preset
                && next_preset != self.theme_preset
            {
                changed |= self.apply_theme_update(Some(next_preset), None, None, cx);
            }
        }
        if event.file == MUX_CONFIG_FILE_NAME {
            self.reload_configured_apps(cx);
            match TerminalBridgeConfig::load_default() {
                Ok(bridge_cfg) if bridge_cfg.enabled != self.terminal_bridge.is_some() => {
                    self.terminal_bridge = TerminalBridgeController::start_if_enabled(bridge_cfg);
                    self.sync_terminal_bridge(self.elapsed_ms());
                    changed = true;
                }
                Ok(_) => {}
                Err(err) => {
                    eprintln!("owo-mux: config hot-reload terminal_bridge warning: {err}");
                }
            }
            if let Some(config_path) = self.host_config_path.clone() {
                match OwoMuxConfig::load_from_path(&config_path) {
                    Ok(parsed) => {
                        changed |= self.reconcile_remote_hosts_from_config(parsed.hosts, cx);
                    }
                    Err(err) => {
                        eprintln!("owo-mux: config hot-reload hosts warning: {err}");
                    }
                }
            }
        }
        changed
    }

    /// Refreshes the native macOS application menu bar with current saved workspace presets.
    pub(crate) fn refresh_app_menus(&self, cx: &mut Context<Self>) {
        let presets = default_workspace_presets_dir()
            .and_then(|dir| list_workspace_presets(&dir).ok())
            .unwrap_or_default();
        cx.set_menus(crate::build_app_menus_with_workspaces(&presets));
    }

    /// Returns `true` when any modal, floating menu, or popover overlay is open above the terminal surfaces.
    fn has_open_overlay(&self, cx: &App) -> bool {
        self.has_open_modal_overlay()
            || self.sidebar_context_menu.is_some()
            || self.buddy_picker.is_some()
            || self.tickets.has_open_runbook_popover()
            || self.open_terminal_context_menu(cx).is_some()
    }

    /// Returns `true` while any full-window modal overlay is open and native `WKWebView`s must stay occluded.
    pub(crate) fn has_open_modal_overlay(&self) -> bool {
        self.command_palette.is_some()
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
        let center_occluded = occluded
            || self.buddy_picker.is_some()
            || self.sidebar_context_menu.is_some()
            || self.tickets.has_open_runbook_popover();
        self.center_webview.set_occluded(center_occluded);
        if !self.can_show_artifact_hover_preview() {
            self.dismiss_artifact_hover_preview_internal();
        }
    }

    /// Dismisses competing full-window modals, transient popovers, terminal selection drags, and right-drawer drags
    /// before opening `Cmd+K` or `Cmd+Shift+S` (`RULE-027`).
    fn prepare_for_full_window_modal(&mut self, cx: &mut Context<Self>) {
        self.runtime.cancel_pending_prompt_edits();
        self.dismiss_transient_overlays(cx);
        self.end_all_pane_interactions(cx);
        if self.right_drawer_resize.end_drag() {
            self.artifact_panel.invalidate_bounds();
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
        #[cfg(any(test, feature = "sim-harness"))]
        {
            self.sim_sidebar_render_count = self.sim_sidebar_render_count.saturating_add(1);
        }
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
        let active_close_hold = self
            .close_button_hold
            .as_ref()
            .filter(|hold| match &hold.target {
                CloseHoldTarget::Session(id) => controller.session(*id).is_some(),
                CloseHoldTarget::Folder(id) => controller.folder(id).is_some(),
            })
            .map(|hold| (hold.target.clone(), hold.progress_at(Instant::now())));
        let menu_items = build_sidebar_menu_items(
            self.center_webview.open_tabs(),
            self.center_webview.active_view(),
        );
        let app_menu_items = build_sidebar_app_menu_items(
            &self.configured_apps,
            controller.sessions(),
            controller.active_session_id(),
        );
        render_sidebar_panel(
            controller,
            &mut self.buddies,
            sidebar_mode,
            &menu_items,
            &app_menu_items,
            &self.ecosystem_badges,
            active_sidebar_rename,
            active_buddy_picker_session_id,
            active_sidebar_drag,
            active_close_hold,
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
        let active_plugin = resolve_active_context_plugin(
            active_tab,
            self.active_context_override.as_ref(),
            dictation_visible,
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
        let preview_matches_open_session =
            self.artifact_hover_preview
                .active_preview()
                .is_none_or(|active| {
                    self.runtime
                        .controller()
                        .session(active.key.session_id)
                        .is_some()
                });
        if active_plugin != ContextPluginId::Artifacts
            || !self.can_show_artifact_hover_preview()
            || !preview_matches_open_session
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
        let (all_artifacts, artifacts_count) = if active_plugin == ContextPluginId::Artifacts {
            let all = self.runtime.all_discovered_artifacts();
            self.artifact_section_collapse
                .prune_closed(self.runtime.controller().sessions());
            (all, 0)
        } else {
            (Vec::new(), self.runtime.total_discovered_artifact_count())
        };
        let controller = self.runtime.controller();
        render_right_drawer(
            controller,
            RightDrawerProps {
                active_plugin,
                dictation_visible,
                helper_panel: HelperPanelProps {
                    pane: self.helper_terminal_pane.clone(),
                },
                addons: &self.addons_state,
                width_px: drawer_width_px,
                is_resizing: self.right_drawer_resize.is_dragging(),
                tickets: &self.tickets,
                tickets_subtitle,
                now_ms,
                artifact_list: ArtifactListProps {
                    items: &all_artifacts,
                    section_collapse: &self.artifact_section_collapse,
                    local_host_id: self.runtime.local_host_id(),
                    loading_status: self.remote_artifact_fetch.in_flight_label(),
                    error_message: self.artifact_panel.error_message(),
                    show_configure_hosts: self.artifact_panel.show_configure_hosts(),
                    preview,
                    sharing_keys: &self.in_flight_artifact_shares,
                    is_refreshing: self.is_artifacts_refreshing(),
                },
                artifacts_count,
                transcripts: &self.transcripts_panel,
                wasm_plugins: &wasm_plugins,
            },
            self.theme_colors,
            cx,
        )
        .into_any_element()
    }

    /// Renders the Bottom Status Bar inside `StatusBarPanelView` for `AnyView::cached` isolation.
    fn render_status_bar_panel_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let breathing_now_ms = if self.sim_mode {
            SIM_BREATHING_NOW_MS
        } else {
            self.elapsed_ms()
        };
        match self.build_status_bar_view() {
            Some(view) => render_status_bar(
                &view,
                &self.ecosystem_badges,
                self.theme_colors,
                self.app_settings.debug_mode,
                self.debug_hud_open,
                breathing_now_ms,
                cx,
            )
            .into_any_element(),
            None => div().into_any_element(),
        }
    }

    /// Toggles inline animated Buddy sprites (`PanelSlot::BuddiesSliver`) inside the Left Sidebar.
    pub(crate) fn toggle_buddies_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.runtime.toggle_panel(PanelSlot::BuddiesSliver) {
            Ok(_) => {
                self.last_error = None;
                self.buddy_picker = None;
                self.focus_center_terminal(window, cx);
                self.reschedule_deadline_timer(cx);
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }
}

impl Render for CockpitShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let debug_render_start =
            (self.app_settings.debug_mode && self.debug_hud_open && !self.sim_mode)
                .then(Instant::now);
        self.pending_scoped_shell_notify = false;
        if self.main_window_id.is_none() {
            self.main_window_id = macos_window::cg_window_id_from_window(window);
        }
        if self.pending_helper_focus {
            self.pending_helper_focus = false;
            self.focus_docked_helper_pane(window, cx);
        } else if self.pending_terminal_focus {
            self.pending_terminal_focus = false;
            self.focus_center_terminal(window, cx);
        }
        let colors = self.theme_colors;
        let now_ms = self.elapsed_ms();
        if self.sync_last_error_toast(now_ms) {
            self.reschedule_deadline_timer_if_sooner(cx);
        }
        self.sync_center_stage_to_active_session(cx);
        self.sync_modal_webview_occlusion();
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
        self.sync_terminal_drop_bridge_acceptance(cx);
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
        let center_stage_panel: AnyElement = if self.center_webview.is_terminal() {
            self.webview_cursor_preserved = false;
            terminal_panel.into_any_element()
        } else {
            let is_sharing_artifact = self
                .center_webview
                .active_view()
                .artifact_path()
                .is_some_and(|path| {
                    self.in_flight_artifact_shares
                        .contains(&center_artifact_share_key(path))
                });
            render_center_stage_webview_panel(
                self.center_webview.active_view(),
                self.center_webview.last_error(),
                is_sharing_artifact,
                self.sim_mode,
                colors,
                cx,
            )
        };
        let ambient_panel = ambient_visible.then(|| {
            let ambient_cached_style = StyleRefinement::default()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(crate::theme::AMBIENT_SLIVER_HEIGHT_PX));
            AnyView::from(self.ambient_view.clone()).cached(ambient_cached_style)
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
        let debug_hud_overlays = (self.app_settings.debug_mode && self.debug_hud_open).then(|| {
            let hud_snapshot = self.build_debug_hud_snapshot(now_ms);
            (
                render_debug_hud_left_overlay(&hud_snapshot, ambient_visible, colors, window, cx),
                render_debug_hud_right_overlay(&hud_snapshot, ambient_visible, colors, window, cx),
            )
        });
        if let Some(start) = debug_render_start {
            let elapsed_us = u32::try_from(start.elapsed().as_micros()).unwrap_or(u32::MAX);
            self.debug_frame_timings.record_frame_us(elapsed_us.max(1));
        }
        div()
            .id("owo-mux-root")
            .relative()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::handle_open_settings))
            .on_action(cx.listener(Self::handle_reset_layout))
            .on_action(cx.listener(Self::handle_toggle_command_palette))
            .on_action(cx.listener(Self::handle_toggle_tickets_kanban))
            .on_action(cx.listener(Self::handle_toggle_system_monitor))
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_key_up(cx.listener(Self::handle_key_up))
            .on_modifiers_changed(cx.listener(Self::handle_modifiers_changed))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, _window, cx| {
                    shell.runtime.cancel_pending_prompt_edits();
                    let mut changed = false;
                    if shell.dismiss_all_terminal_context_menus(cx) {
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
                    if shell.close_button_hold.take().is_some() {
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
                    if shell.dismiss_all_terminal_context_menus(cx) {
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
                    if shell.close_button_hold.take().is_some() {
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
                            .child(center_stage_panel)
                            .when_some(status_bar_element, |el, bar| el.child(bar))
                            .when_some(ambient_panel, |el, sliver| el.child(sliver))
                            .when_some(debug_hud_overlays, |el, (left_hud, right_hud)| {
                                el.child(left_hud).child(right_hud)
                            }),
                    )
                    .when_some(right_drawer_panel, |el, panel| el.child(panel)),
            )
            .when_some(buddy_picker_overlay, |el, picker| el.child(picker))
            .when_some(
                self.open_terminal_context_menu(cx),
                |el, (role, menu_state)| {
                    el.child(self.render_terminal_context_menu(
                        role,
                        &menu_state,
                        viewport_size,
                        cx,
                    ))
                },
            )
            .when_some(sidebar_context_menu, |el, (target, click_pos)| {
                el.child(self.render_sidebar_context_menu(target, click_pos, viewport_size, cx))
            })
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
