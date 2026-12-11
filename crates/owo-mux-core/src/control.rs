use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(any(test, feature = "sim"))]
use crate::agents::AgentRegistry;
use crate::ambient::AmbientPreset;
#[cfg(any(test, feature = "sim"))]
use crate::ambient::AmbientSliverState;
use crate::artifact_discovery::DiscoveredArtifact;
use crate::artifacts::{ArtifactError, ArtifactKind};
#[cfg(any(test, feature = "sim"))]
use crate::artifacts::{ArtifactOpenRoute, ArtifactResolver};
use crate::assets::{
    AssetError, AssetRegistry, CustomAmbientSpec, CustomBuddyAsset, CustomBuddyFrameInput,
    CustomBuddyState, CustomPaletteAsset, LOCAL_PACK_BUDDY_PREFIX, validate_asset_id,
    validate_buddy_selection_id, validate_custom_ambient_id, validate_custom_palette_id,
};
#[cfg(any(test, feature = "sim"))]
use crate::assets::{local_pack_character_id, parse_local_pack_character_id};
use crate::bridges::{AddonLifecycleAction, OwOAddonId, SpeakTabMode};
use crate::buddies::{
    BuddyError, BuddyStateController, BuddyViewState, CustomSpriteGrid, MAX_CUSTOM_NOTE_CHARS,
    parse_species_name,
};
use crate::controller::CockpitController;
#[cfg(any(test, feature = "sim"))]
use crate::debug_perf::{DEBUG_MODE_REQUIRED_ERROR, run_debug_benchmark_suite};
#[cfg(any(test, feature = "sim"))]
use crate::domain::{ArtifactTarget, Host};
use crate::domain::{
    ExternalAppTarget, HostId, HostKind, Panel, PanelSlot, RightDrawerTab, Session, SessionId,
    SessionIndicator, SessionShareMode, SessionStatus, Ticket, TicketId, TicketState,
    validate_external_app_subtitle,
};
use crate::error::CoreError;
use crate::file_logger::{
    LogLevel, RECENT_LOG_CAPACITY, current_log_path, error_count, recent_log_lines,
};
use crate::ghostty_config::{
    GhosttyImportReport, MAX_GHOSTTY_CONFIG_BYTES, default_ghostty_config_paths,
    load_ghostty_config_file, parse_ghostty_config,
};
use crate::host_config::{
    OwoMuxConfig, RemoteHostConfig, parse_toml_string, read_default_config_file,
    strip_toml_comment, validate_host_id,
};
use crate::icon_packs::{BuddyIconId, IconPackId};
use crate::input::{KeyModifiers, TerminalKeyInput, encode_key_input, encode_paste_bytes};
use crate::json::{JsonValue, decode_base64, decode_base64_bounded, encode_base64, parse_json};
use crate::mcp_policy::{
    ApprovalDecision, McpApprovalQueue, McpPolicyDecision, McpPolicyLoadOutcome, McpPolicyTier,
    StagedApprovalAction, StagedApprovalCard, is_valid_approval_id,
};
use crate::mux_apps::{ConfiguredMuxApp, validate_mux_app_id};
#[cfg(any(test, feature = "sim"))]
use crate::mux_apps::{find_matching_session_for_configured_app, resolve_launch_invocation};
use crate::notifications::{
    MAX_TOAST_ACTION_LABEL_CHARS, MAX_TOAST_BODY_CHARS, MAX_TOAST_TITLE_CHARS, Toast, ToastAction,
    ToastActionButton, ToastId, ToastKind, ToastPushOutcome, resolve_toast_accent_color,
    serialize_toast_payload,
};
#[cfg(any(test, feature = "sim"))]
use crate::notifications::{SimBellPlayer, ToastCenter, ToastRequest};
#[cfg(any(test, feature = "sim"))]
use crate::owo_ui::center_view_for_session;
use crate::owo_ui::{CenterStageView, MuxBuiltInSurface, OwOUiSurface, OwOUiWebViewTarget};
use crate::power::KeepAliveSummary;
#[cfg(any(test, feature = "sim"))]
use crate::power::{KeepAliveController, PowerEnvironment, SimPowerAssertion};
use crate::presets::{WorkspacePreset, validate_workspace_preset_slug};
#[cfg(any(test, feature = "sim"))]
use crate::presets::{
    plan_preset_launch, resolve_workspace_preset_sessions_in_memory, snapshot_workspace_preset,
};
use crate::runtime::CockpitRuntime;
#[cfg(any(test, feature = "sim"))]
use crate::runtime::resolve_created_session_title;
use crate::session_backend::SessionBackend;
#[cfg(any(test, feature = "sim"))]
use crate::session_backend::SimSessionBackend;
use crate::session_persistence::SidebarMode;
use crate::settings::{
    AppSettings, DefaultSidebarMode, MAX_TERMINAL_FONT_SIZE_PX, MAX_TOAST_AUTO_DISMISS_SECS,
    MIN_TERMINAL_FONT_SIZE_PX, MIN_TOAST_AUTO_DISMISS_SECS, NotificationSettings,
    StatusBarSettings, clamp_terminal_font_size_px, clamp_toast_auto_dismiss_secs,
    notification_settings_to_json_map, status_bar_settings_to_json_map,
};
use crate::terminal::TerminalBackend;
#[cfg(any(test, feature = "sim"))]
use crate::terminal::{SimTerminalBackend, TerminalSize};
use crate::terminal_settings::{
    ANSI_PALETTE_LEN, MAX_CURSOR_OPACITY_PERCENT, MAX_MINIMUM_CONTRAST_TENTHS,
    MAX_MOUSE_SCROLL_MULTIPLIER, MAX_SCROLLBACK_LIMIT_BYTES, MAX_TERMINAL_LINE_HEIGHT_PERCENT,
    MAX_TERMINAL_PADDING_PX, MIN_CURSOR_OPACITY_PERCENT, MIN_MINIMUM_CONTRAST_TENTHS,
    MIN_MOUSE_SCROLL_MULTIPLIER, MIN_TERMINAL_LINE_HEIGHT_PERCENT, MIN_TERMINAL_PADDING_PX,
    SettingsTab, TerminalPalettePreset, TerminalSettings, TerminalSettingsUpdate,
    parse_terminal_settings_update_json_map, terminal_settings_to_json_map,
};
use crate::theme::{
    ThemeColors, ThemeOverrides, ThemePreset, format_hex_rgb_color, parse_hex_rgb_color,
};
#[cfg(any(test, feature = "sim"))]
use crate::tickets::{
    DEFAULT_DISPATCH_AGENT, DEFAULT_DISPATCH_HOST, DispatchRequest, TicketRecord, group_tickets,
    plan_worktree_dispatch_with_registry,
};
use crate::tickets::{
    DispatchPlan, RepoSlug, TicketFilter, TicketSyncPhase, is_valid_agent_command,
};

/// Supported MCP JSON-RPC protocol revision advertised during `initialize`.
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
/// Canonical `owo-ctl` SemVer 2.0.0 wire protocol version advertised by OwO Mux.
pub const OWO_CTL_PROTOCOL_SEMVER: &str = "2.0.0";
/// Minimum `owo-ctl` SemVer 2.0.0 wire protocol version accepted by OwO Mux.
pub const OWO_CTL_MIN_PROTOCOL_SEMVER: &str = "2.0.0";
/// Canonical MCP server name advertised in `initialize.result.serverInfo.name`.
pub const MCP_SERVER_NAME: &str = "owo-mux";
/// Relative path under `$HOME` for the user-only `0o600` macOS control Unix domain socket.
pub const DEFAULT_CONTROL_SOCKET_RELATIVE_PATH: &str =
    "Library/Application Support/owo/mux/control.sock";
/// Maximum byte length of a Unix socket path that fits macOS's 104-byte `sockaddr_un.sun_path` with NUL terminator.
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 103;
/// Maximum byte length of a single newline-delimited JSON-RPC control or MCP message (1 MiB).
pub const MAX_CONTROL_MESSAGE_BYTES: usize = 1_048_576;
/// Maximum number of discovered chat artifacts included in a `get_state` response (64 items * 4 KiB stays well below the 1 MiB socket message cap while counts remain exact).
pub const MAX_CONTROL_STATE_DISCOVERED_ARTIFACTS: usize = 64;
/// Maximum byte length accepted in a single `send_keys` payload (64 KiB).
pub const MAX_SEND_KEYS_BYTES: usize = 65_536;
/// Maximum number of named special/control key events accepted in a single `send_keys` request (`PROG-051`).
pub const MAX_SEND_KEY_EVENTS: usize = 256;
/// Maximum byte length of a registered custom Rust -> WASM Panel identifier.
pub const MAX_WASM_PANEL_ID_LEN: usize = 64;
/// Maximum GPUI main-thread heartbeat age in milliseconds before `health` reports `ui_stalled` (`PROG-013`, `PROG-051`).
///
/// Five seconds absorbs transient macOS window occlusion or render spikes while still flagging a wedged UI loop.
pub const DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS: u64 = 5_000;
/// Maximum number of parent-PID hops walked when checking whether a Unix socket peer descends from an OwO Mux PTY (`PROG-051`).
pub const MAX_PROCESS_ANCESTRY_DEPTH: usize = 64;
/// Standard JSON-RPC 2.0 parse error code.
pub const JSONRPC_PARSE_ERROR: i64 = -32700;
/// Standard JSON-RPC 2.0 invalid request error code.
pub const JSONRPC_INVALID_REQUEST: i64 = -32600;
/// Standard JSON-RPC 2.0 method not found error code.
pub const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
/// Standard JSON-RPC 2.0 invalid params error code.
pub const JSONRPC_INVALID_PARAMS: i64 = -32602;
/// Standard JSON-RPC 2.0 internal error code.
pub const JSONRPC_INTERNAL_ERROR: i64 = -32603;
/// Application JSON-RPC error code returned fail-closed when an `orchestrate` tool is called without opt-in.
pub const JSONRPC_CAPABILITY_DENIED: i64 = -32001;
/// Application JSON-RPC error code returned when a tool fails at execution time (unknown Session, bad path, etc.).
pub const JSONRPC_EXECUTION_ERROR: i64 = -32002;
/// Built-in Panel identifiers reserved so custom WASM Panel ids can never shadow `reload_panel` targets.
const RESERVED_PANEL_IDS: &[&str] = &[
    "sidebar",
    "buddies-sliver",
    "buddies_sliver",
    "terminal",
    "tickets",
    "artifact",
];
/// Default terminal columns used by `SimControlServer`.
#[cfg(any(test, feature = "sim"))]
const SIM_TERMINAL_COLS: u16 = 80;
/// Default terminal rows used by `SimControlServer`.
#[cfg(any(test, feature = "sim"))]
const SIM_TERMINAL_ROWS: u16 = 24;
/// Default terminal cell width in pixels used by `SimControlServer`.
#[cfg(any(test, feature = "sim"))]
const SIM_CELL_WIDTH_PX: u32 = 8;
/// Default terminal cell height in pixels used by `SimControlServer`.
#[cfg(any(test, feature = "sim"))]
const SIM_CELL_HEIGHT_PX: u32 = 16;

/// Typed domain errors returned across MCP protocol parsing, capability checks, and Unix control socket seams (`PROG-069`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlError {
    /// Input JSON failed RFC 8259 parsing or exceeded message size/depth limits.
    ParseError(String),
    /// JSON-RPC 2.0 envelope was malformed (missing `jsonrpc: "2.0"`, `method`, or invalid `id` type).
    InvalidRequest(String),
    /// Requested JSON-RPC method is not supported by the MCP server.
    MethodNotFound(String),
    /// Requested MCP tool name is not recognized.
    UnknownTool(String),
    /// Tool arguments failed schema or boundary validation before any mutation (`PROG-064`).
    InvalidParams { tool: String, message: String },
    /// Tool requires a higher capability tier (such as `orchestrate`) that is disabled fail-closed.
    CapabilityDenied {
        tool: String,
        tier: CapabilityTier,
        reason: String,
    },
    /// Unix domain socket path exceeded macOS's `sun_path` limit or contained invalid bytes.
    SocketPathTooLong {
        path: PathBuf,
        byte_len: usize,
        max_bytes: usize,
    },
    /// Another live OwO Mux instance is already listening on the target control socket.
    AlreadyListening { path: PathBuf },
    /// Control socket path pointed to an unsafe file type (symlink or non-socket) or failed mode verification.
    UnsafeSocketPath { path: PathBuf, reason: String },
    /// Running OwO Mux desktop app was not reachable on `control.sock`.
    ServerUnavailable { path: PathBuf, message: String },
    /// A control command failed during execution against the live cockpit state.
    ExecutionFailed(String),
    /// Wrapped core domain error.
    Core(CoreError),
    /// Wrapped Artifact validation error.
    Artifact(ArtifactError),
    /// Wrapped Buddy validation error.
    Buddy(BuddyError),
    /// Wrapped local custom Asset validation or persistence error.
    Asset(AssetError),
    /// Underlying OS I/O error with context.
    Io { context: String, message: String },
}

impl ControlError {
    /// Maps this error to its stable JSON-RPC 2.0 numeric error code (`PROG-069`).
    pub const fn jsonrpc_code(&self) -> i64 {
        match self {
            Self::ParseError(_) => JSONRPC_PARSE_ERROR,
            Self::InvalidRequest(_) => JSONRPC_INVALID_REQUEST,
            Self::MethodNotFound(_) => JSONRPC_METHOD_NOT_FOUND,
            Self::UnknownTool(_)
            | Self::InvalidParams { .. }
            | Self::Asset(
                AssetError::InvalidId { .. }
                | AssetError::ReservedId { .. }
                | AssetError::PayloadTooLarge { .. }
                | AssetError::Validation { .. },
            ) => JSONRPC_INVALID_PARAMS,
            Self::CapabilityDenied { .. } => JSONRPC_CAPABILITY_DENIED,
            Self::ExecutionFailed(_)
            | Self::Core(_)
            | Self::Artifact(_)
            | Self::Buddy(_)
            | Self::Asset(
                AssetError::NotFound { .. }
                | AssetError::LimitExceeded { .. }
                | AssetError::UnsafePath { .. }
                | AssetError::UnsupportedVersion { .. }
                | AssetError::Io { .. },
            )
            | Self::ServerUnavailable { .. } => JSONRPC_EXECUTION_ERROR,
            Self::SocketPathTooLong { .. }
            | Self::AlreadyListening { .. }
            | Self::UnsafeSocketPath { .. }
            | Self::Io { .. } => JSONRPC_INTERNAL_ERROR,
        }
    }
}

impl fmt::Display for ControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ParseError(msg) => write!(f, "JSON parse error: {msg}"),
            Self::InvalidRequest(msg) => write!(f, "invalid JSON-RPC request: {msg}"),
            Self::MethodNotFound(method) => write!(f, "unknown JSON-RPC method: {method}"),
            Self::UnknownTool(tool) => write!(f, "unknown MCP tool: {tool}"),
            Self::InvalidParams { tool, message } => {
                write!(f, "invalid parameters for tool `{tool}`: {message}")
            }
            Self::CapabilityDenied { tool, tier, reason } => {
                write!(
                    f,
                    "capability denied for `{tool}` (requires `{}` tier): {reason}",
                    tier.as_str()
                )
            }
            Self::SocketPathTooLong {
                path,
                byte_len,
                max_bytes,
            } => write!(
                f,
                "Unix socket path {} is {byte_len} bytes (max {max_bytes})",
                path.display()
            ),
            Self::AlreadyListening { path } => {
                write!(
                    f,
                    "another live OwO Mux instance is already listening on {}",
                    path.display()
                )
            }
            Self::UnsafeSocketPath { path, reason } => {
                write!(f, "unsafe control socket path {}: {reason}", path.display())
            }
            Self::ServerUnavailable { path, message } => {
                write!(
                    f,
                    "OwO Mux control socket {} is unavailable ({message}); launch OwO Mux first",
                    path.display()
                )
            }
            Self::ExecutionFailed(msg) => write!(f, "{msg}"),
            Self::Core(err) => write!(f, "{err}"),
            Self::Artifact(err) => write!(f, "{err}"),
            Self::Buddy(err) => write!(f, "{err}"),
            Self::Asset(err) => write!(f, "{err}"),
            Self::Io { context, message } => write!(f, "{context}: {message}"),
        }
    }
}

impl std::error::Error for ControlError {}

impl From<CoreError> for ControlError {
    fn from(value: CoreError) -> Self {
        Self::Core(value)
    }
}

impl From<ArtifactError> for ControlError {
    fn from(value: ArtifactError) -> Self {
        Self::Artifact(value)
    }
}

impl From<BuddyError> for ControlError {
    fn from(value: BuddyError) -> Self {
        Self::Buddy(value)
    }
}

impl From<AssetError> for ControlError {
    fn from(value: AssetError) -> Self {
        Self::Asset(value)
    }
}

/// Capability tier governing each OwO Mux MCP tool per `ADR-0004`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CapabilityTier {
    /// Read-only inspection and non-mutating focus/window navigation (`focus_session`, `cycle_session`, `focus_next_attention`, `activate`, enabled by default).
    Read,
    /// Visual customization: Panels, Artifacts, Rust -> WASM Panels, themes, and Buddies (enabled by default).
    Customize,
    /// High-privilege cross-session orchestration and Ticket dispatch/launcher control (fail-closed by default in MCP).
    Orchestrate,
}

impl CapabilityTier {
    /// Lowercase wire name for error reporting and tool metadata.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Customize => "customize",
            Self::Orchestrate => "orchestrate",
        }
    }
}

/// Returns the capability tier for a known MCP tool name before parameter parsing (`PROG-064`).
///
/// `activate`, `focus_session`, `cycle_session`, `focus_next_attention`, and `focus_ticket` belong
/// to `CapabilityTier::Read` because navigating focus does not mutate sessions or send input.
/// `create_session`, `close_session`, `dispatch_ticket`, all Ticket Dispatch launcher tools,
/// `send_keys`, `read_terminal`, and `quit` belong to `CapabilityTier::Orchestrate` so
/// `owo-mux mcp` stays fail-closed against cross-session exfiltration, command substitution, or
/// destructive actions (`ADR-0004`).
/// Canonical Pillar 5 MCP wire tool prefix for OwO Mux (`owo_mux_<action>`).
pub const MCP_TOOL_PREFIX: &str = "owo_mux_";

/// Formats a bare action name or already-prefixed wire name as canonical `owo_mux_<action>`.
pub fn canonical_mcp_tool_name(name: &str) -> String {
    if name.starts_with(MCP_TOOL_PREFIX) {
        name.to_string()
    } else {
        format!("{MCP_TOOL_PREFIX}{name}")
    }
}

/// Strips the canonical `owo_mux_` wire prefix when present, keeping bare names as a 1-release alias.
pub fn strip_mcp_tool_prefix(name: &str) -> &str {
    name.strip_prefix(MCP_TOOL_PREFIX).unwrap_or(name)
}

pub fn tool_tier_by_name(tool_name: &str) -> Option<CapabilityTier> {
    match strip_mcp_tool_prefix(tool_name) {
        "get_state"
        | "get_settings"
        | "get_recent_logs"
        | "list_terminal_themes"
        | "list_panels"
        | "get_keep_alive_status"
        | "list_sessions"
        | "get_session_status"
        | "get_session_stage_rect"
        | "list_configured_apps"
        | "list_presets"
        | "list_agent_profiles"
        | "list_unattached_tmux_panes"
        | "list_session_history"
        | "list_local_buddy_packs"
        | "refresh_speak_transcripts"
        | "focus_session"
        | "cycle_session"
        | "focus_next_attention"
        | "activate"
        | "list_tickets"
        | "focus_ticket"
        | "get_approval"
        | "list_palettes"
        | "list_ambients"
        | "list_buddy_sprites"
        | "browser.dom_snapshot"
        | "browser_dom_snapshot"
        | "browser.console_logs"
        | "browser_console_logs"
        | "browser.network_log"
        | "browser_network_log" => Some(CapabilityTier::Read),
        "update_settings"
        | "import_ghostty_config"
        | "send_toast"
        | "dismiss_toasts"
        | "navigate_ui"
        | "toggle_panel"
        | "reset_layout"
        | "open_artifact"
        | "close_artifact"
        | "open_artifact_in_browser"
        | "show_terminal_keep_tabs"
        | "open_sample_artifact"
        | "open_ui_surface"
        | "close_ui_surface"
        | "close_center_view"
        | "register_wasm_panel"
        | "reload_panel"
        | "set_layout"
        | "set_theme"
        | "toggle_keep_alive"
        | "request_lid_sleep_approval"
        | "set_ticket_filter"
        | "set_buddy_species"
        | "set_buddy_sprite"
        | "set_buddy_note"
        | "rename_session"
        | "create_folder"
        | "rename_folder"
        | "set_folder_collapsed"
        | "move_session_to_folder"
        | "ungroup_folder"
        | "reorder_sidebar_items"
        | "delete_session_history_entry"
        | "clear_session_history"
        | "delete_preset"
        | "refresh_all"
        | "refresh_tickets"
        | "refresh_artifacts"
        | "refresh_system_monitor"
        | "launch_speak"
        | "select_speak_tab"
        | "open_speak_transcript"
        | "close_speak_transcript"
        | "select_system_monitor_host"
        | "preview_ambient"
        | "clear_ambient_preview"
        | "next_ambient_preset"
        | "cycle_panel_layout"
        | "toggle_drawer_section"
        | "dismiss_ticket_dispatch_notice"
        | "register_external_app_session"
        | "release_external_app_session"
        | "set_session_status"
        | "create_palette"
        | "delete_palette"
        | "create_ambient"
        | "delete_ambient"
        | "create_buddy_sprite"
        | "delete_buddy_sprite"
        | "save_preset"
        | "toggle_debug_hud"
        | "run_debug_benchmark"
        | "browser.navigate"
        | "browser_navigate"
        | "browser.reload"
        | "browser_reload"
        | "browser.back"
        | "browser_back"
        | "browser.forward"
        | "browser_forward" => Some(CapabilityTier::Customize),
        "create_session"
        | "close_session"
        | "close_folder"
        | "attach_tmux_pane"
        | "reopen_closed_session"
        | "clear_all_sessions"
        | "clear_scrollback"
        | "copy_terminal_screen"
        | "share_artifact_gist"
        | "ensure_helper_session"
        | "restart_helper_session"
        | "insert_speak_transcript"
        | "nudge_daily_audit"
        | "dispatch_ticket"
        | "open_ticket_launcher"
        | "select_launcher_host"
        | "select_launcher_agent"
        | "confirm_ticket_launcher"
        | "cancel_ticket_launcher"
        | "send_keys"
        | "read_terminal"
        | "capture_screenshot"
        | "launch_configured_app"
        | "launch_preset"
        | "open_suite"
        | "add_remote_host"
        | "remove_remote_host"
        | "manage_addon"
        | "request_orchestrate"
        | "browser.click"
        | "browser_click"
        | "browser.type"
        | "browser_type"
        | "browser.key"
        | "browser_key"
        | "browser.scroll"
        | "browser_scroll"
        | "browser.screenshot"
        | "browser_screenshot"
        | "browser.eval_js"
        | "browser_eval_js"
        | "quit" => Some(CapabilityTier::Orchestrate),
        _ => None,
    }
}

/// Fail-closed capability policy controlling MCP tier access (`off|read-only|prompt-user|allow`),
/// high-privilege `orchestrate` tools, and Pillar 5 `prompt-user` Micro-Approval Card staging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpPolicy {
    /// Effective Pillar 5 policy tier (`off`, `read-only`, `prompt-user`, or `allow`).
    pub tier: McpPolicyTier,
    /// Whether high-privilege `orchestrate` MCP tools (`create_session`, `close_session`, `dispatch_ticket`, `send_keys`, `read_terminal`, `quit`) execute directly without prompting (defaults to `true`).
    pub allow_orchestrate: bool,
    /// Enforce `LOCAL_PEERPID` PTY-ancestry guard rejecting agents inside a Mux PTY (defaults to `false`).
    pub deny_pty_descendants: bool,
    /// Require `LOCAL_PEERTOKEN` + `Security.framework` code-signing verification in addition to unconditional `getpeereid()` (defaults to `false`).
    pub verify_peer_token: bool,
    /// When `true`, `prompt-user` decisions stage 1-click Micro-Approval Cards instead of returning `CapabilityDenied`.
    pub prompt_user_staging: bool,
}

impl Default for McpPolicy {
    fn default() -> Self {
        Self {
            tier: McpPolicyTier::Allow,
            allow_orchestrate: true,
            deny_pty_descendants: false,
            verify_peer_token: false,
            prompt_user_staging: false,
        }
    }
}

impl McpPolicy {
    /// Constructs an explicit `McpPolicy` with `allow_orchestrate` set to `enabled`.
    pub const fn with_orchestrate(enabled: bool) -> Self {
        Self {
            tier: McpPolicyTier::Allow,
            allow_orchestrate: enabled,
            deny_pty_descendants: false,
            verify_peer_token: false,
            prompt_user_staging: false,
        }
    }

    /// Constructs a policy pinned to a specific Pillar 5 `McpPolicyTier`.
    pub const fn with_tier(tier: McpPolicyTier, allow_orchestrate: bool) -> Self {
        let allow_orch = match tier {
            McpPolicyTier::Off | McpPolicyTier::ReadOnly => false,
            McpPolicyTier::PromptUser | McpPolicyTier::Allow => allow_orchestrate,
        };
        Self {
            tier,
            allow_orchestrate: allow_orch,
            deny_pty_descendants: false,
            verify_peer_token: false,
            prompt_user_staging: matches!(tier, McpPolicyTier::PromptUser)
                || (matches!(tier, McpPolicyTier::Allow) && !allow_orch),
        }
    }

    /// Resolves the effective `McpPolicy` from `~/.config/owo/mcp-policy.toml`, CLI flags, and `mux.toml`.
    ///
    /// Defaults to open `Allow` (`allow_orchestrate: true`, `deny_pty_descendants: false`,
    /// `verify_peer_token: false`, `prompt_user_staging: false`) when `mcp-policy.toml` is missing
    /// unless CLI or `mux.toml` explicitly passes `Some(false)`. Any malformed, symlinked, or
    /// insecurely permissioned `mcp-policy.toml` fails closed to `McpPolicyTier::Off`.
    pub fn from_policy_file(
        outcome: &McpPolicyLoadOutcome,
        cli_allow_orchestrate: Option<bool>,
        mux_toml_allow_orchestrate: Option<bool>,
    ) -> Self {
        match outcome {
            McpPolicyLoadOutcome::Loaded(file) => {
                let allow_orch = match file.mux_mode {
                    McpPolicyTier::Off | McpPolicyTier::ReadOnly => false,
                    McpPolicyTier::PromptUser | McpPolicyTier::Allow => {
                        cli_allow_orchestrate.unwrap_or(file.allow_orchestrate)
                    }
                };
                Self {
                    tier: file.mux_mode,
                    allow_orchestrate: allow_orch,
                    deny_pty_descendants: file.deny_pty_descendants,
                    verify_peer_token: file.verify_peer_token,
                    prompt_user_staging: matches!(file.mux_mode, McpPolicyTier::PromptUser)
                        || (file.mux_mode == McpPolicyTier::Allow && !allow_orch),
                }
            }
            McpPolicyLoadOutcome::FailedClosed { .. } => Self {
                tier: McpPolicyTier::Off,
                allow_orchestrate: false,
                deny_pty_descendants: true,
                verify_peer_token: true,
                prompt_user_staging: false,
            },
            McpPolicyLoadOutcome::Missing => Self {
                tier: McpPolicyTier::Allow,
                allow_orchestrate: cli_allow_orchestrate
                    .or(mux_toml_allow_orchestrate)
                    .unwrap_or(true),
                deny_pty_descendants: false,
                verify_peer_token: false,
                prompt_user_staging: false,
            },
        }
    }

    /// Evaluates whether a capability `tier` executes directly, stages a Micro-Approval Card, or is denied.
    pub const fn evaluate_tier(&self, tier: CapabilityTier) -> McpPolicyDecision {
        match self.tier {
            McpPolicyTier::Off => McpPolicyDecision::Deny,
            McpPolicyTier::ReadOnly => match tier {
                CapabilityTier::Read => McpPolicyDecision::Allow,
                CapabilityTier::Customize | CapabilityTier::Orchestrate => McpPolicyDecision::Deny,
            },
            McpPolicyTier::PromptUser => match tier {
                CapabilityTier::Read => McpPolicyDecision::Allow,
                CapabilityTier::Customize => {
                    if self.prompt_user_staging {
                        McpPolicyDecision::PromptUser
                    } else {
                        McpPolicyDecision::Deny
                    }
                }
                CapabilityTier::Orchestrate => {
                    if self.allow_orchestrate {
                        McpPolicyDecision::Allow
                    } else if self.prompt_user_staging {
                        McpPolicyDecision::PromptUser
                    } else {
                        McpPolicyDecision::Deny
                    }
                }
            },
            McpPolicyTier::Allow => match tier {
                CapabilityTier::Read | CapabilityTier::Customize => McpPolicyDecision::Allow,
                CapabilityTier::Orchestrate => {
                    if self.allow_orchestrate {
                        McpPolicyDecision::Allow
                    } else if self.prompt_user_staging {
                        McpPolicyDecision::PromptUser
                    } else {
                        McpPolicyDecision::Deny
                    }
                }
            },
        }
    }

    /// Returns `true` when `tier` is permitted to execute directly without prompting.
    pub const fn allows(&self, tier: CapabilityTier) -> bool {
        matches!(self.evaluate_tier(tier), McpPolicyDecision::Allow)
    }

    /// Returns `true` when tools in `tier` should be advertised in `tools/list`.
    pub const fn exposes_tier_in_tools_list(&self, tier: CapabilityTier) -> bool {
        matches!(
            self.evaluate_tier(tier),
            McpPolicyDecision::Allow | McpPolicyDecision::PromptUser
        )
    }

    /// Evaluates a known tool name fail-closed before argument parsing runs (`PROG-064`).
    pub fn evaluate_tool_name(&self, tool_name: &str) -> Result<McpPolicyDecision, ControlError> {
        let Some(tier) = tool_tier_by_name(tool_name) else {
            return Err(ControlError::UnknownTool(tool_name.to_string()));
        };
        let decision = self.evaluate_tier(tier);
        if decision == McpPolicyDecision::Deny {
            return Err(self.denied_error(tool_name, tier));
        }
        Ok(decision)
    }

    /// Authorizes a known tool name fail-closed for direct execution (`PROG-064`).
    pub fn authorize_tool_name(&self, tool_name: &str) -> Result<(), ControlError> {
        let Some(tier) = tool_tier_by_name(tool_name) else {
            return Err(ControlError::UnknownTool(tool_name.to_string()));
        };
        if self.allows(tier) {
            return Ok(());
        }
        Err(self.denied_error(tool_name, tier))
    }

    /// Evaluates a parsed `ControlCommand` against `self`, enforcing parameter-dependent tier escalations (`PROG-064`).
    pub fn evaluate_command(
        &self,
        command: &ControlCommand,
    ) -> Result<McpPolicyDecision, ControlError> {
        let tier = command.tier();
        let decision = self.evaluate_tier(tier);
        if decision == McpPolicyDecision::Deny {
            return Err(self.denied_error(command.tool_name(), tier));
        }
        Ok(decision)
    }

    /// Authorizes a parsed `ControlCommand` for direct execution (`PROG-064`).
    pub fn authorize_command(&self, command: &ControlCommand) -> Result<(), ControlError> {
        let tier = command.tier();
        if self.allows(tier) {
            return Ok(());
        }
        Err(self.denied_error(command.tool_name(), tier))
    }

    fn denied_error(&self, tool_name: &str, tier: CapabilityTier) -> ControlError {
        let reason = match self.tier {
            McpPolicyTier::Off => {
                "OwO Mux MCP is disabled (`off`) by `~/.config/owo/mcp-policy.toml` (fail-closed)"
                    .into()
            }
            McpPolicyTier::ReadOnly => format!(
                "{} tier is disabled under `read-only` mode in `~/.config/owo/mcp-policy.toml`",
                tier.as_str()
            ),
            McpPolicyTier::PromptUser | McpPolicyTier::Allow => {
                "orchestrate tier is disabled by active policy (`--no-orchestrate`, `[mcp] allow_orchestrate = false` in `~/.config/owo/mux.toml`, or `[services.mux]` in `~/.config/owo/mcp-policy.toml`)".into()
            }
        };
        ControlError::CapabilityDenied {
            tool: tool_name.to_string(),
            tier,
            reason,
        }
    }
}

/// Parsed `[mcp]` configuration loaded from `~/.config/owo/mux.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct McpConfig {
    /// Optional explicit override for `orchestrate` MCP tools (`None` inherits default-open `true`).
    pub allow_orchestrate: Option<bool>,
    /// Optional override for the control Unix domain socket path.
    pub socket_path: Option<PathBuf>,
}

impl McpConfig {
    /// Resolves the canonical config path via `OwoMuxConfig::default_path()` (`RULE-027`).
    pub fn default_config_path() -> Option<PathBuf> {
        OwoMuxConfig::default_path()
    }

    /// Loads `[mcp]` config from the default path, returning fail-closed defaults when missing (`PROG-074`).
    pub fn load_default() -> Result<Self, CoreError> {
        let Some(primary) = Self::default_config_path() else {
            return Ok(Self::default());
        };
        Self::load_from_path(&primary)
    }

    /// Loads and validates `[mcp]` config from `path`, treating missing files as fail-closed defaults (`PROG-074`).
    pub fn load_from_path(path: &Path) -> Result<Self, CoreError> {
        match read_default_config_file(path) {
            Ok(Some(content)) => parse_mcp_config(&content),
            Ok(None) => Ok(Self::default()),
            Err((err_path, err)) => Err(CoreError::InvalidConfig {
                key: err_path.display().to_string(),
                message: format!("failed to read config: {err}"),
            }),
        }
    }

    /// Loads and validates an explicitly requested `--config <path>` file, failing loudly if missing (`PROG-075`).
    pub fn load_required_from_path(path: &Path) -> Result<Self, CoreError> {
        let content = std::fs::read_to_string(path).map_err(|err| CoreError::InvalidConfig {
            key: path.display().to_string(),
            message: format!("failed to read explicit config file: {err}"),
        })?;
        parse_mcp_config(&content)
    }

    /// Resolves and validates the Unix control socket path using CLI override > config.toml > macOS default.
    pub fn resolve_socket_path(
        &self,
        cli_override: Option<&Path>,
    ) -> Result<PathBuf, ControlError> {
        let path = if let Some(override_path) = cli_override {
            expand_tilde_path(override_path)?
        } else if let Some(configured) = &self.socket_path {
            expand_tilde_path(configured)?
        } else {
            let home = read_home_dir()?;
            default_app_control_socket_path(Path::new(&home))
        };
        validate_unix_socket_path(&path)?;
        Ok(path)
    }
}

/// Reads `$HOME` from the environment, failing with `UnsafeSocketPath` if unset or blank.
fn read_home_dir() -> Result<String, ControlError> {
    let home = std::env::var("HOME").map_err(|_| ControlError::UnsafeSocketPath {
        path: PathBuf::from(DEFAULT_CONTROL_SOCKET_RELATIVE_PATH),
        reason: "HOME environment variable is not set".into(),
    })?;
    if home.trim().is_empty() {
        return Err(ControlError::UnsafeSocketPath {
            path: PathBuf::from(DEFAULT_CONTROL_SOCKET_RELATIVE_PATH),
            reason: "HOME environment variable is empty".into(),
        });
    }
    Ok(home)
}

/// Expands a leading `~` or `~/` prefix using `$HOME`, leaving all other paths untouched.
fn expand_tilde_path(path: &Path) -> Result<PathBuf, ControlError> {
    let Some(raw) = path.to_str() else {
        return Ok(path.to_path_buf());
    };
    if raw == "~" {
        return Ok(PathBuf::from(read_home_dir()?));
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return Ok(PathBuf::from(read_home_dir()?).join(rest));
    }
    Ok(path.to_path_buf())
}

/// Computes the canonical macOS Application Support control socket path under `home_dir`.
pub fn default_app_control_socket_path(home_dir: &Path) -> PathBuf {
    home_dir.join(DEFAULT_CONTROL_SOCKET_RELATIVE_PATH)
}

/// Validates that `path` is non-empty, NUL-free, and fits macOS's `sun_path` ceiling (`MAX_UNIX_SOCKET_PATH_BYTES`).
pub fn validate_unix_socket_path(path: &Path) -> Result<(), ControlError> {
    let raw = path.as_os_str().as_encoded_bytes();
    if raw.is_empty() || raw.contains(&0) {
        return Err(ControlError::UnsafeSocketPath {
            path: path.to_path_buf(),
            reason: "socket path cannot be empty or contain NUL bytes".into(),
        });
    }
    if raw.len() > MAX_UNIX_SOCKET_PATH_BYTES {
        return Err(ControlError::SocketPathTooLong {
            path: path.to_path_buf(),
            byte_len: raw.len(),
            max_bytes: MAX_UNIX_SOCKET_PATH_BYTES,
        });
    }
    Ok(())
}

/// Parses and strictly validates the `[mcp]` table from `~/.config/owo/mux.toml` (`PROG-075`).
///
/// Sibling tables (`[hosts]`, `[tickets]`, `[dispatch]`, `[repos]`) are skipped cleanly so all OwO Mux
/// subsystems share one configuration file without adding a third-party TOML dependency (`PROG-026`).
pub fn parse_mcp_config(toml_source: &str) -> Result<McpConfig, CoreError> {
    let mut config = McpConfig::default();
    let mut in_mcp_section = false;
    let mut seen_allow_orchestrate = false;
    let mut seen_socket_path = false;

    for (index, raw_line) in toml_source.lines().enumerate() {
        let line_number = index + 1;
        let stripped = strip_toml_comment(raw_line).trim();
        if stripped.is_empty() {
            continue;
        }

        if let Some(section_name) = parse_toml_table_header(stripped) {
            in_mcp_section = section_name == "mcp";
            continue;
        }

        if !in_mcp_section {
            continue;
        }

        let Some((raw_key, raw_value)) = stripped.split_once('=') else {
            return Err(CoreError::InvalidConfig {
                key: format!("line {line_number}"),
                message: "expected `key = value` inside [mcp]".into(),
            });
        };
        let key = raw_key.trim();
        let value = raw_value.trim();

        match key {
            "allow_orchestrate" => {
                if seen_allow_orchestrate {
                    return Err(CoreError::InvalidConfig {
                        key: "mcp.allow_orchestrate".into(),
                        message: format!("duplicate key on line {line_number}"),
                    });
                }
                seen_allow_orchestrate = true;
                config.allow_orchestrate = Some(match value {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(CoreError::InvalidConfig {
                            key: "mcp.allow_orchestrate".into(),
                            message: format!(
                                "expected boolean true/false on line {line_number}, got {value:?}"
                            ),
                        });
                    }
                });
            }
            "socket_path" => {
                if seen_socket_path {
                    return Err(CoreError::InvalidConfig {
                        key: "mcp.socket_path".into(),
                        message: format!("duplicate key on line {line_number}"),
                    });
                }
                seen_socket_path = true;
                let parsed = parse_toml_string(value, line_number).map_err(|err| {
                    CoreError::InvalidConfig {
                        key: "mcp.socket_path".into(),
                        message: err.to_string(),
                    }
                })?;
                let trimmed = parsed.trim();
                if trimmed.is_empty() || trimmed.contains('\0') {
                    return Err(CoreError::InvalidConfig {
                        key: "mcp.socket_path".into(),
                        message: format!(
                            "socket_path cannot be empty or contain NUL on line {line_number}"
                        ),
                    });
                }
                if !trimmed.starts_with('/') && !trimmed.starts_with("~/") {
                    return Err(CoreError::InvalidConfig {
                        key: "mcp.socket_path".into(),
                        message: format!(
                            "socket_path must be an absolute or ~/... path on line {line_number}"
                        ),
                    });
                }
                if trimmed.starts_with('/') {
                    validate_unix_socket_path(Path::new(trimmed)).map_err(|err| {
                        CoreError::InvalidConfig {
                            key: "mcp.socket_path".into(),
                            message: err.to_string(),
                        }
                    })?;
                }
                config.socket_path = Some(PathBuf::from(trimmed));
            }
            other => {
                return Err(CoreError::InvalidConfig {
                    key: format!("mcp.{other}"),
                    message: format!("unknown key inside [mcp] on line {line_number}"),
                });
            }
        }
    }

    Ok(config)
}

/// Recognizes valid TOML `[table]` or `[[array-table]]` headers without misparsing sibling array literals.
fn parse_toml_table_header(stripped: &str) -> Option<&str> {
    if let Some(inner) = stripped
        .strip_prefix("[[")
        .and_then(|rest| rest.strip_suffix("]]"))
    {
        let trimmed = inner.trim();
        if is_valid_table_name(trimmed) {
            return Some(trimmed);
        }
        return None;
    }
    if let Some(inner) = stripped
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        let trimmed = inner.trim();
        if is_valid_table_name(trimmed) {
            return Some(trimmed);
        }
    }
    None
}

/// Returns `true` if `name` is a non-empty, comma-free TOML table header identifier.
fn is_valid_table_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'"' | b'\'' | b' ')
        })
        && !name.contains(',')
}

/// Named Panel layout presets applied by `set_layout`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutPreset {
    /// Sidebar, inline Buddies, and Tickets visible; Artifact hidden.
    Default,
    /// Sidebar visible (condensed in the desktop shell), inline Buddies enabled; Tickets and Artifact hidden for Terminal focus.
    Focus,
    /// Sidebar, inline Buddies, and Artifact visible; Tickets hidden for side-by-side review.
    Review,
}

impl LayoutPreset {
    /// Parses a case-insensitive layout preset name.
    pub fn parse(raw: &str) -> Result<Self, ControlError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" => Ok(Self::Default),
            "focus" => Ok(Self::Focus),
            "review" => Ok(Self::Review),
            _ => Err(ControlError::InvalidParams {
                tool: "set_layout".into(),
                message: format!(
                    "unknown layout preset `{raw}` (expected default, focus, or review)"
                ),
            }),
        }
    }

    /// Lowercase wire identifier for this layout preset.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Focus => "focus",
            Self::Review => "review",
        }
    }

    /// Returns `(sidebar, buddies_sliver, tickets, artifact)` default visibilities for this preset.
    pub const fn panel_visibility(self) -> (bool, bool, bool, bool) {
        match self {
            Self::Default => (true, true, true, false),
            Self::Focus => (true, true, false, false),
            Self::Review => (true, true, false, true),
        }
    }
}

/// Metadata for a Rust -> WASM visualization Panel registered via `register_wasm_panel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredWasmPanel {
    /// Unique identifier used to address or reload this WASM Panel.
    pub id: String,
    /// Human-readable header label shown when the Panel is active.
    pub title: String,
    /// Validated local filesystem path to the built WASM bundle or HTML entry point.
    pub path: String,
}

/// Sprite customization payload validated for `set_buddy_sprite`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuddySpriteCommand {
    /// Switches the Session's Buddy to a built-in OwO Standard character sprite.
    Species(crate::domain::BuddySpecies),
    /// Switches the Session's Buddy to any built-in icon across registered Icon Packs (`"<pack>:<slug>"`).
    Icon(BuddyIconId),
    /// Switches the Session's Buddy to a saved multi-state custom Buddy character (`assets/buddies/<id>/`).
    CustomBuddy {
        /// Validated custom Buddy asset slug.
        id: String,
    },
    /// Replaces the Session's Buddy sprite with a validated custom RGBA bitmap.
    CustomRgba {
        /// Sprite width in pixels.
        width: u32,
        /// Sprite height in pixels.
        height: u32,
        /// Original base64-encoded RGBA payload preserved for persistence/wire echo.
        rgba_base64: String,
        /// Decoded RGBA bytes (`width * height * 4` bytes) ready for GPUI rendering.
        rgba: Vec<u8>,
    },
    /// Clears any species or custom sprite override, reverting to the deterministic default.
    Clear,
}

/// Pure-Rust Host transport connection state serialized in `get_state` (`PROG-012`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostConnectionStatus {
    /// Local macOS Host running direct native PTYs.
    Local,
    /// Remote SSH Host establishing its initial `tmux -C` control-mode handshake.
    Connecting,
    /// Remote SSH Host with a live, handshaken `tmux -C` control-mode stream.
    Connected,
    /// Remote SSH Host backing off and retrying after a dropped socket or transport error.
    Reconnecting {
        /// Consecutive reconnect attempt counter (1-based).
        attempt: u32,
        /// Most recent transport or handshake error message, if any.
        last_error: Option<String>,
    },
    /// Remote SSH Host worker is stopped or unavailable.
    Disconnected,
}

impl HostConnectionStatus {
    /// Lowercase machine-readable wire identifier for JSON responses.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Reconnecting { .. } => "reconnecting",
            Self::Disconnected => "disconnected",
        }
    }
}

/// Maximum number of recent scrollback + viewport lines requested in a single `read_terminal` call.
pub const MAX_READ_TERMINAL_SCROLLBACK_LINES: usize = 5_000;

/// Maximum tail line offset accepted by `read_terminal`.
pub const MAX_READ_TERMINAL_OFFSET: usize = 50_000;

/// Output text format for `read_terminal` and `copy_terminal_screen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalOutputFormat {
    /// Raw trimmed plain text lines.
    #[default]
    Plain,
    /// Terminal output converted to GFM markdown via `markdown_copy::render_to_markdown`.
    Markdown,
}

impl TerminalOutputFormat {
    /// Parses a case-insensitive `"plain"` or `"markdown"` format string.
    pub fn parse(tool: &str, raw: &str) -> Result<Self, ControlError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "plain" => Ok(Self::Plain),
            "markdown" | "md" => Ok(Self::Markdown),
            _ => Err(ControlError::InvalidParams {
                tool: tool.into(),
                message: format!("unknown format `{raw}` (expected `plain` or `markdown`)"),
            }),
        }
    }

    /// Lowercase wire identifier (`"plain"` or `"markdown"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Markdown => "markdown",
        }
    }
}

/// Target terminal pane role for scrollback clear and screen copy controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalRoleTarget {
    /// Main center-stage terminal pane.
    #[default]
    Center,
    /// Docked OwO Helper terminal pane.
    Helper,
}

impl TerminalRoleTarget {
    /// Parses a case-insensitive `"center"` or `"helper"` terminal role string.
    pub fn parse(tool: &str, raw: &str) -> Result<Self, ControlError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "center" => Ok(Self::Center),
            "helper" => Ok(Self::Helper),
            _ => Err(ControlError::InvalidParams {
                tool: tool.into(),
                message: format!("unknown terminal role `{raw}` (expected `center` or `helper`)"),
            }),
        }
    }

    /// Lowercase wire identifier (`"center"` or `"helper"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Center => "center",
            Self::Helper => "helper",
        }
    }
}

/// Kind of built-in sample artifact to materialize and open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SampleArtifactKind {
    /// Bundled sample Rust -> WASM artifact.
    #[default]
    Wasm,
    /// Bundled sample HTML artifact.
    Html,
}

impl SampleArtifactKind {
    /// Parses a case-insensitive `"wasm"` or `"html"` sample artifact kind.
    pub fn parse(tool: &str, raw: &str) -> Result<Self, ControlError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "wasm" => Ok(Self::Wasm),
            "html" => Ok(Self::Html),
            _ => Err(ControlError::InvalidParams {
                tool: tool.into(),
                message: format!(
                    "unknown sample artifact kind `{raw}` (expected `wasm` or `html`)"
                ),
            }),
        }
    }

    /// Lowercase wire identifier (`"wasm"` or `"html"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wasm => "wasm",
            Self::Html => "html",
        }
    }
}

/// Filter tab identifier for the OwO Speak transcripts drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeakTabTarget {
    /// All dictations and meetings.
    All,
    /// Push-to-talk / hands-free dictations only.
    Dictations,
    /// Dual-stream meeting transcripts only.
    Meetings,
    /// Sentinel snippets only.
    Snippets,
}

impl SpeakTabTarget {
    /// Parses a case-insensitive Speak filter tab identifier.
    pub fn parse(tool: &str, raw: &str) -> Result<Self, ControlError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Ok(Self::All),
            "dictations" | "dictation" => Ok(Self::Dictations),
            "meetings" | "meeting" => Ok(Self::Meetings),
            "snippets" | "snippet" => Ok(Self::Snippets),
            _ => Err(ControlError::InvalidParams {
                tool: tool.into(),
                message: format!(
                    "unknown speak tab `{raw}` (expected `all`, `dictations`, `meetings`, or `snippets`)"
                ),
            }),
        }
    }

    /// Lowercase wire identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Dictations => "dictations",
            Self::Meetings => "meetings",
            Self::Snippets => "snippets",
        }
    }
}

/// Right-drawer section target for `toggle_drawer_section`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawerSectionTarget {
    /// Per-session section in the Tickets drawer.
    Tickets,
    /// Per-session section in the Artifacts drawer.
    Artifacts,
}

impl DrawerSectionTarget {
    /// Parses a case-insensitive `"tickets"` or `"artifacts"` drawer section target.
    pub fn parse(tool: &str, raw: &str) -> Result<Self, ControlError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tickets" | "ticket" => Ok(Self::Tickets),
            "artifacts" | "artifact" => Ok(Self::Artifacts),
            _ => Err(ControlError::InvalidParams {
                tool: tool.into(),
                message: format!("unknown drawer `{raw}` (expected `tickets` or `artifacts`)"),
            }),
        }
    }

    /// Lowercase wire identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tickets => "tickets",
            Self::Artifacts => "artifacts",
        }
    }
}

/// Parses a panel slot identifier (`sidebar`, `buddies`/`buddies_sliver`, `terminal`, `tickets`, `artifact`, `transcripts`/`dictation`) (`RULE-027`).
pub fn parse_panel_slot(tool: &str, raw: &str) -> Result<PanelSlot, ControlError> {
    match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "sidebar" => Ok(PanelSlot::Sidebar),
        "buddies" | "buddies_sliver" => Ok(PanelSlot::BuddiesSliver),
        "terminal" => Ok(PanelSlot::Terminal),
        "tickets" => Ok(PanelSlot::Tickets),
        "artifact" | "artifacts" => Ok(PanelSlot::Artifact),
        "transcript" | "transcripts" | "dictation" => Ok(PanelSlot::Transcripts),
        _ => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!(
                "unknown panel slot `{raw}` (expected sidebar, buddies, terminal, tickets, artifact, transcripts, or dictation)"
            ),
        }),
    }
}

/// Parses a Tickets Panel filter identifier (`all`, `current-repo`, `frontier`, `active`, or `blocked`) (`RULE-027`).
pub fn parse_ticket_filter(tool: &str, raw: &str) -> Result<TicketFilter, ControlError> {
    TicketFilter::parse(raw).ok_or_else(|| ControlError::InvalidParams {
        tool: tool.into(),
        message: format!(
            "unknown ticket filter `{raw}` (expected all, current-repo, frontier, active, or blocked)"
        ),
    })
}

/// Target selector for `focus_session`, addressing a Session by stable ID or 1-based Sidebar index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusTarget {
    /// Focus a specific Session by its numeric `SessionId`.
    SessionId(SessionId),
    /// Focus a Session by its 1-based position in deterministic Sidebar order.
    Index(usize),
}

/// Deterministic Sidebar traversal direction for `cycle_session` (never MRU).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CycleDirection {
    /// Advance to the next Session in Sidebar order, wrapping to the first.
    Next,
    /// Move to the previous Session in Sidebar order, wrapping to the last.
    Prev,
}

impl CycleDirection {
    /// Parses a case-insensitive `"next"` or `"prev"` cycle direction string.
    pub fn parse(raw: &str) -> Result<Self, ControlError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "next" => Ok(Self::Next),
            "prev" => Ok(Self::Prev),
            _ => Err(ControlError::InvalidParams {
                tool: "cycle_session".into(),
                message: format!("unknown cycle direction `{raw}` (expected `next` or `prev`)"),
            }),
        }
    }

    /// Returns the lowercase wire identifier (`"next"` or `"prev"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Next => "next",
            Self::Prev => "prev",
        }
    }
}

/// Parses a human-readable special or control key name (such as `ctrl-c`, `escape`, `page-up`,
/// `shift-tab`, or `up`) into a validated `TerminalKeyInput` backed by `encode_key_input` (`PROG-064`).
pub fn parse_terminal_key_name(raw: &str) -> Result<TerminalKeyInput, ControlError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ControlError::InvalidParams {
            tool: "send_keys".into(),
            message: "key name cannot be empty".into(),
        });
    }

    let normalized = trimmed.to_ascii_lowercase();
    let mut modifiers = KeyModifiers::default();
    let mut rest = normalized.as_str();

    loop {
        if let Some(after) = rest.strip_prefix("ctrl-") {
            if modifiers.control {
                return Err(ControlError::InvalidParams {
                    tool: "send_keys".into(),
                    message: format!("duplicate `ctrl-` modifier in key `{raw}`"),
                });
            }
            modifiers.control = true;
            rest = after;
        } else if let Some(after) = rest.strip_prefix("alt-") {
            if modifiers.alt {
                return Err(ControlError::InvalidParams {
                    tool: "send_keys".into(),
                    message: format!("duplicate `alt-` modifier in key `{raw}`"),
                });
            }
            modifiers.alt = true;
            rest = after;
        } else if let Some(after) = rest.strip_prefix("shift-") {
            if modifiers.shift {
                return Err(ControlError::InvalidParams {
                    tool: "send_keys".into(),
                    message: format!("duplicate `shift-` modifier in key `{raw}`"),
                });
            }
            modifiers.shift = true;
            rest = after;
        } else {
            break;
        }
    }

    let key = match rest {
        "enter" | "return" => {
            if modifiers.control || (modifiers.alt && modifiers.shift) {
                return Err(ControlError::InvalidParams {
                    tool: "send_keys".into(),
                    message: format!("unsupported modifier combination for key `{raw}`"),
                });
            }
            "enter"
        }
        "escape" | "esc" => {
            if modifiers.control || modifiers.alt || modifiers.shift {
                return Err(ControlError::InvalidParams {
                    tool: "send_keys".into(),
                    message: format!("unsupported modifier combination for key `{raw}`"),
                });
            }
            "escape"
        }
        "tab" => {
            if modifiers.control || modifiers.alt {
                return Err(ControlError::InvalidParams {
                    tool: "send_keys".into(),
                    message: format!("unsupported modifier combination for key `{raw}`"),
                });
            }
            "tab"
        }
        "backtab" => {
            if modifiers.control || modifiers.alt || modifiers.shift {
                return Err(ControlError::InvalidParams {
                    tool: "send_keys".into(),
                    message: format!("unsupported modifier combination for key `{raw}`"),
                });
            }
            modifiers.shift = true;
            "tab"
        }
        "backspace" | "bs" => {
            if modifiers.control || modifiers.shift {
                return Err(ControlError::InvalidParams {
                    tool: "send_keys".into(),
                    message: format!("unsupported modifier combination for key `{raw}`"),
                });
            }
            "backspace"
        }
        "space" => {
            if modifiers.shift {
                return Err(ControlError::InvalidParams {
                    tool: "send_keys".into(),
                    message: format!("unsupported modifier combination for key `{raw}`"),
                });
            }
            "space"
        }
        "up" => "up",
        "down" => "down",
        "left" => "left",
        "right" => "right",
        "home" => "home",
        "end" => "end",
        "insert" => "insert",
        "delete" | "del" => "delete",
        "page-up" | "pageup" => "pageup",
        "page-down" | "pagedown" => "pagedown",
        "f1" | "f2" | "f3" | "f4" | "f5" | "f6" | "f7" | "f8" | "f9" | "f10" | "f11" | "f12" => {
            rest
        }
        other
            if (modifiers.control || modifiers.alt)
                && other.len() == 1
                && other.as_bytes()[0].is_ascii_graphic() =>
        {
            if modifiers.control && modifiers.shift {
                return Err(ControlError::InvalidParams {
                    tool: "send_keys".into(),
                    message: format!("unsupported modifier combination for key `{raw}`"),
                });
            }
            other
        }
        _ => {
            return Err(ControlError::InvalidParams {
                tool: "send_keys".into(),
                message: format!(
                    "unsupported key name `{raw}` (expected ctrl-<key>, escape, tab, enter, backspace, space, up, down, left, right, home, end, page-up, page-down, insert, delete, or f1..f12)"
                ),
            });
        }
    };

    let input = TerminalKeyInput {
        key: key.to_string(),
        key_char: None,
        modifiers,
    };

    if encode_key_input(&input, false).is_none() || encode_key_input(&input, true).is_none() {
        return Err(ControlError::InvalidParams {
            tool: "send_keys".into(),
            message: format!("unsupported key combination `{raw}`"),
        });
    }

    Ok(input)
}

/// Requested mutation to the custom Needs-Attention highlight color in `update_settings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttentionColorUpdate {
    /// Clears any custom override so the active Theme Preset's default `status_attention` applies.
    Default,
    /// Applies an explicit `0xRRGGBB` highlight color override.
    Color(u32),
}

impl AttentionColorUpdate {
    /// Converts this update into the `Option<u32>` stored in `AppSettings::attention_color`.
    pub const fn to_option(self) -> Option<u32> {
        match self {
            Self::Default => None,
            Self::Color(rgb) => Some(rgb),
        }
    }

    /// Formats this update as its canonical wire string (`"default"` or `"#RRGGBB"`).
    pub fn to_wire_string(self) -> String {
        match self {
            Self::Default => "default".into(),
            Self::Color(rgb) => format_hex_rgb_color(rgb),
        }
    }
}

/// Partial notification settings patch accepted by `update_settings` and `owo-mux ctl settings set`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NotificationSettingsUpdate {
    /// Optional master toggle for bottom-right toast overlays.
    pub toast_enabled: Option<bool>,
    /// Optional master toggle for non-blocking macOS Bell chimes.
    pub bell_enabled: Option<bool>,
    /// Optional toggle between auto-dismiss (`true`) and click-to-dismiss (`false`).
    pub auto_dismiss: Option<bool>,
    /// Optional auto-dismiss lifetime in seconds (`2..=60`).
    pub auto_dismiss_secs: Option<u64>,
    /// Optional toggle for `NeedsAttention` notifications.
    pub notify_on_attention: Option<bool>,
    /// Optional toggle for `Error` notifications.
    pub notify_on_error: Option<bool>,
    /// Optional toggle for `Info` and Ticket-Done completion notifications.
    pub notify_on_info: Option<bool>,
    /// Optional custom `#RRGGBB` override (or `Default` reset) for `Info` toasts.
    pub toast_info_color: Option<AttentionColorUpdate>,
    /// Optional custom `#RRGGBB` override (or `Default` reset) for `NeedsAttention` toasts.
    pub toast_attention_color: Option<AttentionColorUpdate>,
    /// Optional custom `#RRGGBB` override (or `Default` reset) for `Error` toasts.
    pub toast_error_color: Option<AttentionColorUpdate>,
    /// Optional custom `#RRGGBB` override (or `Default` reset) for `Success` toasts.
    pub toast_success_color: Option<AttentionColorUpdate>,
}

impl NotificationSettingsUpdate {
    /// Returns `true` when no notification fields were specified in the patch.
    pub const fn is_empty(&self) -> bool {
        self.toast_enabled.is_none()
            && self.bell_enabled.is_none()
            && self.auto_dismiss.is_none()
            && self.auto_dismiss_secs.is_none()
            && self.notify_on_attention.is_none()
            && self.notify_on_error.is_none()
            && self.notify_on_info.is_none()
            && self.toast_info_color.is_none()
            && self.toast_attention_color.is_none()
            && self.toast_error_color.is_none()
            && self.toast_success_color.is_none()
    }

    /// Applies every specified field in `self` onto `target` in place (`RULE-027`).
    pub fn apply_to(&self, target: &mut NotificationSettings) {
        if let Some(enabled) = self.toast_enabled {
            target.toast_enabled = enabled;
        }
        if let Some(enabled) = self.bell_enabled {
            target.bell_enabled = enabled;
        }
        if let Some(enabled) = self.auto_dismiss {
            target.auto_dismiss = enabled;
        }
        if let Some(secs) = self.auto_dismiss_secs {
            target.auto_dismiss_secs = clamp_toast_auto_dismiss_secs(secs);
        }
        if let Some(enabled) = self.notify_on_attention {
            target.notify_on_attention = enabled;
        }
        if let Some(enabled) = self.notify_on_error {
            target.notify_on_error = enabled;
        }
        if let Some(enabled) = self.notify_on_info {
            target.notify_on_info = enabled;
        }
        if let Some(color) = self.toast_info_color {
            target.toast_info_color = color.to_option();
        }
        if let Some(color) = self.toast_attention_color {
            target.toast_attention_color = color.to_option();
        }
        if let Some(color) = self.toast_error_color {
            target.toast_error_color = color.to_option();
        }
        if let Some(color) = self.toast_success_color {
            target.toast_success_color = color.to_option();
        }
    }
}

/// Partial Bottom Status Bar settings patch accepted by `update_settings` and `owo-mux ctl settings set`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatusBarSettingsUpdate {
    /// Optional master toggle showing or hiding the Bottom Status Bar.
    pub visible: Option<bool>,
    /// Optional toggle for active Session context window percentage (`ctx 27%`).
    pub show_context_window: Option<bool>,
    /// Optional toggle for 5-hour rolling plan quota (`5h 32% ⟳3h36m`).
    pub show_5h_quota: Option<bool>,
    /// Optional toggle for 7-day rolling plan quota (`7d 5% ⟳6d8h`).
    pub show_7d_quota: Option<bool>,
    /// Optional toggle for signed 7-day burn-rate pace (`pace +4%`).
    pub show_pace: Option<bool>,
    /// Optional toggle for active subagent count (`⚡2`).
    pub show_subagents: Option<bool>,
    /// Optional toggle for the active Session folder basename in the center group.
    pub show_folder: Option<bool>,
    /// Optional toggle for the Daily Audit button in the center group.
    pub show_audit_button: Option<bool>,
    /// Optional toggle for the right-hand clickable System Monitor / Keep Alive pill.
    pub show_system_summary: Option<bool>,
}

impl StatusBarSettingsUpdate {
    /// Returns `true` when no status bar fields were specified in the patch.
    pub const fn is_empty(&self) -> bool {
        self.visible.is_none()
            && self.show_context_window.is_none()
            && self.show_5h_quota.is_none()
            && self.show_7d_quota.is_none()
            && self.show_pace.is_none()
            && self.show_subagents.is_none()
            && self.show_folder.is_none()
            && self.show_audit_button.is_none()
            && self.show_system_summary.is_none()
    }

    /// Applies every specified field in `self` onto `target` in place (`RULE-027`).
    pub fn apply_to(&self, target: &mut StatusBarSettings) {
        if let Some(enabled) = self.visible {
            target.visible = enabled;
        }
        if let Some(enabled) = self.show_context_window {
            target.show_context_window = enabled;
        }
        if let Some(enabled) = self.show_5h_quota {
            target.show_5h_quota = enabled;
        }
        if let Some(enabled) = self.show_7d_quota {
            target.show_7d_quota = enabled;
        }
        if let Some(enabled) = self.show_pace {
            target.show_pace = enabled;
        }
        if let Some(enabled) = self.show_subagents {
            target.show_subagents = enabled;
        }
        if let Some(enabled) = self.show_folder {
            target.show_folder = enabled;
        }
        if let Some(enabled) = self.show_audit_button {
            target.show_audit_button = enabled;
        }
        if let Some(enabled) = self.show_system_summary {
            target.show_system_summary = enabled;
        }
    }
}

/// Action button target supported by MCP/CLI `send_toast`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastActionRequest {
    /// Opens Settings in the `mux` webview Session (defaults to label `"Configure"`).
    OpenSettings,
}

impl ToastActionRequest {
    /// Lowercase wire name for `send_toast` serialization.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenSettings => "open_settings",
        }
    }

    /// Builds the corresponding `ToastActionButton` using `custom_label` or the default label.
    pub fn into_button(self, custom_label: Option<&str>) -> ToastActionButton {
        match self {
            Self::OpenSettings => match custom_label.map(str::trim).filter(|s| !s.is_empty()) {
                Some(label) => ToastActionButton::new(label, ToastAction::OpenSettings),
                None => ToastActionButton::configure_settings(),
            },
        }
    }
}

/// Parses an optional `send_toast` `action` wire value (`open_settings` or `configure`) (`RULE-027`).
pub fn parse_toast_action_arg(tool: &str, raw: &str) -> Result<ToastActionRequest, ControlError> {
    match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "open_settings" | "configure" | "settings" => Ok(ToastActionRequest::OpenSettings),
        _ => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("unknown toast action `{raw}` (expected open_settings or configure)"),
        }),
    }
}

/// Validates a numeric `auto_dismiss_secs` in `2.0..=60.0` seconds (`RULE-027`, `PROG-064`).
pub fn parse_toast_auto_dismiss_secs_f64(tool: &str, value: f64) -> Result<u64, ControlError> {
    let min = MIN_TOAST_AUTO_DISMISS_SECS as f64;
    let max = MAX_TOAST_AUTO_DISMISS_SECS as f64;
    if !value.is_finite() || value < min || value > max {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!(
                "auto_dismiss_secs must be within {MIN_TOAST_AUTO_DISMISS_SECS}..={MAX_TOAST_AUTO_DISMISS_SECS}, got `{value}`"
            ),
        });
    }
    Ok(clamp_toast_auto_dismiss_secs(value.round() as u64))
}

/// Parses a Needs-Attention color specification (`#RRGGBB`, named swatch, or `"default"`) (`RULE-027`).
pub fn parse_attention_color_spec(
    tool: &str,
    raw: &str,
) -> Result<AttentionColorUpdate, ControlError> {
    let trimmed = raw.trim();
    if let Some(rgb) = parse_hex_rgb_color(trimmed) {
        return Ok(AttentionColorUpdate::Color(rgb));
    }
    let normalized = trimmed.to_ascii_lowercase().replace(['_', ' '], "-");
    match normalized.as_str() {
        "default" | "palette-default" | "none" => Ok(AttentionColorUpdate::Default),
        "amber" => Ok(AttentionColorUpdate::Color(0xFBBF24)),
        "cyan" => Ok(AttentionColorUpdate::Color(0x22D3EE)),
        "violet" => Ok(AttentionColorUpdate::Color(0xA78BFA)),
        "emerald" => Ok(AttentionColorUpdate::Color(0x34D399)),
        "coral" => Ok(AttentionColorUpdate::Color(0xFF7A59)),
        "crisp-white" | "white" => Ok(AttentionColorUpdate::Color(0xF5F5F5)),
        "crisp-ink" | "ink" => Ok(AttentionColorUpdate::Color(0x18181B)),
        _ => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!(
                "invalid attention_color `{raw}` (expected #RRGGBB, default, amber, cyan, violet, emerald, coral, crisp-white, or crisp-ink)"
            ),
        }),
    }
}

/// Parses an `AmbientPreset` wire name (`harmonic_ribbons`, `topographic_isolines`, `constellation_telemetry`, `precision_oscilloscope`, `architectural_horizon`, `watchmaker_orbital_arcs`, or legacy aliases), normalizing hyphens and spaces (`RULE-027`).
pub fn parse_ambient_preset_arg(tool: &str, raw: &str) -> Result<AmbientPreset, ControlError> {
    let normalized = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    AmbientPreset::from_slug(&normalized).ok_or_else(|| ControlError::InvalidParams {
        tool: tool.into(),
        message: format!(
            "unknown ambient preset `{raw}` (expected harmonic_ribbons, topographic_isolines, constellation_telemetry, precision_oscilloscope, architectural_horizon, or watchmaker_orbital_arcs)"
        ),
    })
}

/// Parses either a built-in `ThemePreset` or a validated custom palette slug (accepting optional `custom:` prefix) (`RULE-027`).
pub fn parse_theme_or_custom_palette_arg(
    tool: &str,
    raw: &str,
) -> Result<(Option<ThemePreset>, Option<String>), ControlError> {
    let trimmed = raw.trim();
    if let Some(custom_raw) = trimmed.strip_prefix("custom:") {
        let id =
            validate_custom_palette_id(custom_raw).map_err(|err| ControlError::InvalidParams {
                tool: tool.into(),
                message: err.to_string(),
            })?;
        return Ok((None, Some(id)));
    }
    if let Ok(preset) = ThemePreset::parse(trimmed) {
        return Ok((Some(preset), None));
    }
    let id = validate_custom_palette_id(trimmed).map_err(|_| ControlError::InvalidParams {
        tool: tool.into(),
        message: format!(
            "unknown theme preset `{raw}` (expected built-in preset or valid custom palette slug [a-z0-9][a-z0-9_-]{{0,47}})"
        ),
    })?;
    Ok((None, Some(id)))
}

/// Parses either a built-in `AmbientPreset` or a validated custom ambient slug (accepting optional `custom:` prefix) (`RULE-027`).
pub fn parse_ambient_or_custom_arg(
    tool: &str,
    raw: &str,
) -> Result<(Option<AmbientPreset>, Option<String>), ControlError> {
    let trimmed = raw.trim();
    if let Some(custom_raw) = trimmed.strip_prefix("custom:") {
        let id =
            validate_custom_ambient_id(custom_raw).map_err(|err| ControlError::InvalidParams {
                tool: tool.into(),
                message: err.to_string(),
            })?;
        return Ok((None, Some(id)));
    }
    let normalized = trimmed.to_ascii_lowercase().replace(['-', ' '], "_");
    if let Some(preset) = AmbientPreset::from_slug(&normalized) {
        return Ok((Some(preset), None));
    }
    let id = validate_custom_ambient_id(trimmed).map_err(|_| ControlError::InvalidParams {
        tool: tool.into(),
        message: format!(
            "unknown ambient preset `{raw}` (expected built-in preset or valid custom ambient slug [a-z0-9][a-z0-9_-]{{0,47}})"
        ),
    })?;
    Ok((None, Some(id)))
}

/// Parses a strict `DefaultSidebarMode` argument (`expanded` or `condensed`) (`RULE-027`).
pub fn parse_default_sidebar_mode_arg(
    tool: &str,
    raw: &str,
) -> Result<DefaultSidebarMode, ControlError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "expanded" => Ok(DefaultSidebarMode::Expanded),
        "condensed" => Ok(DefaultSidebarMode::Condensed),
        _ => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("unknown sidebar mode `{raw}` (expected expanded or condensed)"),
        }),
    }
}

/// Parses a strict live `SidebarMode` argument (`expanded` or `condensed`) (`RULE-027`).
pub fn parse_sidebar_mode_arg(tool: &str, raw: &str) -> Result<SidebarMode, ControlError> {
    parse_default_sidebar_mode_arg(tool, raw).map(DefaultSidebarMode::to_sidebar_mode)
}

/// Parses a right-drawer tab argument (`tickets`, `artifacts`/`artifact`, or `transcripts`/`dictation`) (`RULE-027`).
pub fn parse_right_drawer_tab_arg(tool: &str, raw: &str) -> Result<RightDrawerTab, ControlError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tickets" => Ok(RightDrawerTab::Tickets),
        "artifact" | "artifacts" => Ok(RightDrawerTab::Artifact),
        "transcript" | "transcripts" | "dictation" => Ok(RightDrawerTab::Transcripts),
        _ => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!(
                "unknown right drawer tab `{raw}` (expected tickets, artifacts, dictation, or transcripts)"
            ),
        }),
    }
}

/// Validates a numeric terminal font size in `9.0..=28.0` logical pixels and rounds to `u8` (`RULE-027`, `PROG-064`).
pub fn parse_terminal_font_size_f64(tool: &str, value: f64) -> Result<u8, ControlError> {
    let min = f64::from(MIN_TERMINAL_FONT_SIZE_PX);
    let max = f64::from(MAX_TERMINAL_FONT_SIZE_PX);
    if !value.is_finite() || value < min || value > max {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!(
                "terminal_font_size_px must be within {MIN_TERMINAL_FONT_SIZE_PX}..={MAX_TERMINAL_FONT_SIZE_PX}, got `{value}`"
            ),
        });
    }
    Ok(clamp_terminal_font_size_px(value.round() as u8))
}

/// Strongly-typed UI navigation directive executed by `navigate_ui` (`owo-mux ctl ui ...`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiNavigationTarget {
    /// Open/focus or close the `mux` webview Session that hosts OwO Mux Settings.
    Settings {
        /// `true` to open/focus Settings, `false` to close every `mux` Session.
        open: bool,
        /// Optional tab opened as route `#/<tab>` (`appearance`, `terminal`, `workspace`, `alerts`, `hosts`).
        tab: Option<SettingsTab>,
    },
    /// Open or close the 4-column Tickets Kanban board zoom modal.
    Kanban {
        /// `true` to open Kanban, `false` to close it.
        open: bool,
    },
    /// Open (targeting `ticket_id`) or close the Ticket Detail zoom modal.
    TicketDetail {
        /// `true` to open Ticket Detail, `false` to close it.
        open: bool,
        /// Target Ticket ID when `open` is `true`.
        ticket_id: Option<TicketId>,
    },
    /// Open (with optional initial `query`) or close the Cmd+K Command Palette modal.
    CommandPalette {
        /// `true` to open Command Palette, `false` to close it.
        open: bool,
        /// Optional initial search query prefilled when opening.
        query: Option<String>,
    },
    /// Open (targeting optional `session_id`, defaulting to active Session) or close the Buddy Character Picker popover.
    IconPicker {
        /// `true` to open the Buddy icon picker, `false` to close it.
        open: bool,
        /// Optional target Session ID when opening.
        session_id: Option<SessionId>,
    },
    /// Open or close the floating Ambient Style Picker popover beneath the ambient bar.
    AmbientPicker {
        /// `true` to open the ambient style picker (showing the bar if hidden), `false` to close it.
        open: bool,
    },
    /// Open or close the multi-Host System Monitor modal overlay (`⌘S`).
    SystemMonitor {
        /// `true` to open the System Monitor modal, `false` to close it.
        open: bool,
    },
    /// Open or close the Cmd+Shift+S Session Tracker built-in WebView Session.
    SessionTracker {
        /// `true` to open or focus the Session Tracker WebView Session, `false` to close it.
        open: bool,
    },
    /// Open (targeting `ticket_id`) or close the clickable runbook step-progress popover.
    RunbookPopover {
        /// `true` to open the runbook step-progress popover, `false` to close it.
        open: bool,
        /// Target Ticket ID carrying a `runbook:*` label when `open` is `true`.
        ticket_id: Option<TicketId>,
    },
    /// Open or close the Minecraft F3-style live performance HUD overlay (requires `debug_mode == true`).
    DebugHud {
        /// `true` to open the Debug HUD overlay, `false` to close it.
        open: bool,
    },
    /// Switch the Left Sessions Sidebar display mode (`Expanded` or `Condensed`).
    SidebarMode(SidebarMode),
    /// Open the unified right drawer on `Tickets` or `Artifact` (`artifacts`).
    RightTab(RightDrawerTab),
    /// Enter (`Some(true)`), exit (`Some(false)`), or toggle (`None`) non-native borderless full screen.
    BorderlessFullScreen {
        /// `Some(true)` to enter, `Some(false)` to exit, or `None` to toggle.
        enabled: Option<bool>,
    },
}

impl UiNavigationTarget {
    /// Returns the canonical snake_case target identifier for wire serialization.
    pub const fn target_wire_name(&self) -> &'static str {
        match self {
            Self::Settings { .. } => "settings",
            Self::Kanban { .. } => "kanban",
            Self::TicketDetail { .. } => "ticket_detail",
            Self::CommandPalette { .. } => "command_palette",
            Self::IconPicker { .. } => "icon_picker",
            Self::AmbientPicker { .. } => "ambient_picker",
            Self::SystemMonitor { .. } => "system_monitor",
            Self::SessionTracker { .. } => "session_tracker",
            Self::RunbookPopover { .. } => "runbook_popover",
            Self::DebugHud { .. } => "debug_hud",
            Self::SidebarMode(_) => "sidebar_mode",
            Self::RightTab(_) => "right_tab",
            Self::BorderlessFullScreen { .. } => "borderless_fullscreen",
        }
    }

    /// Returns the canonical action wire identifier (`open`, `close`, `expanded`, `condensed`, `tickets`, `artifacts`, `on`, `off`, `toggle`).
    pub const fn action_wire_name(&self) -> &'static str {
        match self {
            Self::Settings { open, .. }
            | Self::Kanban { open }
            | Self::TicketDetail { open, .. }
            | Self::CommandPalette { open, .. }
            | Self::IconPicker { open, .. }
            | Self::AmbientPicker { open }
            | Self::SystemMonitor { open }
            | Self::SessionTracker { open }
            | Self::RunbookPopover { open, .. }
            | Self::DebugHud { open } => {
                if *open {
                    "open"
                } else {
                    "close"
                }
            }
            Self::SidebarMode(SidebarMode::Expanded) => "expanded",
            Self::SidebarMode(SidebarMode::Condensed) => "condensed",
            Self::RightTab(RightDrawerTab::Tickets) => "tickets",
            Self::RightTab(RightDrawerTab::Artifact) => "artifacts",
            Self::RightTab(RightDrawerTab::Transcripts) => "transcripts",
            Self::BorderlessFullScreen {
                enabled: Some(true),
            } => "on",
            Self::BorderlessFullScreen {
                enabled: Some(false),
            } => "off",
            Self::BorderlessFullScreen { enabled: None } => "toggle",
        }
    }
}

/// Global top-left logical macOS screen rectangle and visibility snapshot for a Session's center stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StageRectSnapshot {
    /// Tracked Session numeric identifier.
    pub session_id: SessionId,
    /// `true` when this Session is currently the active selected Session in OwO Mux.
    pub selected: bool,
    /// `true` when the main OwO Mux window is visible (not hidden or miniaturized).
    pub mux_visible: bool,
    /// `true` when OwO Mux OR the registered external app (`pid` or `bundle_id`) is frontmost; `false` when any other macOS app is frontmost.
    pub mux_frontmost: bool,
    /// `true` when OwO Mux is in native macOS Full Screen (`NSWindowStyleMask::FullScreen`); `false` in normal and borderless full screen.
    pub native_fullscreen: bool,
    /// Center stage left edge in global top-left logical macOS screen points.
    pub x: i32,
    /// Center stage top edge in global top-left logical macOS screen points.
    pub y: i32,
    /// Center stage width in logical macOS points.
    pub width: u32,
    /// Center stage height in logical macOS points.
    pub height: u32,
}

impl StageRectSnapshot {
    /// Serializes this snapshot to its exact wire JSON object contract.
    pub fn to_json(&self) -> JsonValue {
        let mut obj = BTreeMap::new();
        obj.insert("session_id".into(), session_id_to_json(self.session_id));
        obj.insert("selected".into(), JsonValue::Bool(self.selected));
        obj.insert("mux_visible".into(), JsonValue::Bool(self.mux_visible));
        obj.insert("mux_frontmost".into(), JsonValue::Bool(self.mux_frontmost));
        obj.insert(
            "native_fullscreen".into(),
            JsonValue::Bool(self.native_fullscreen),
        );
        obj.insert("x".into(), JsonValue::Integer(i64::from(self.x)));
        obj.insert("y".into(), JsonValue::Integer(i64::from(self.y)));
        obj.insert("width".into(), JsonValue::Integer(i64::from(self.width)));
        obj.insert("height".into(), JsonValue::Integer(i64::from(self.height)));
        JsonValue::Object(obj)
    }
}

/// Target OwO Mux macOS window captured by `capture_screenshot` (`owo-mux ctl screenshot`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScreenshotWindow {
    /// Primary OwO Mux cockpit window (`CockpitShell`).
    #[default]
    Main,
    /// OwO Mux Settings: the main window while the `mux` webview Session is open.
    Settings,
}

impl ScreenshotWindow {
    /// Parses a case-insensitive screenshot target window (`main` or `settings`).
    pub fn parse(tool: &str, raw: &str) -> Result<Self, ControlError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "main" | "cockpit" => Ok(Self::Main),
            "settings" => Ok(Self::Settings),
            _ => Err(ControlError::InvalidParams {
                tool: tool.into(),
                message: format!("unknown screenshot window `{raw}` (expected main or settings)"),
            }),
        }
    }

    /// Returns the canonical lowercase wire identifier (`"main"` or `"settings"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Settings => "settings",
        }
    }
}

/// Strongly-typed control command covering all 115 OwO Mux control/MCP tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlCommand {
    /// Reads the complete live cockpit state snapshot (Hosts, Sessions, Panels, Layout, Theme, Settings, UI overlays, Windows, Keep Alive, Artifacts, Tickets, Dispatch Launcher, and `last_error`).
    GetState,
    /// Reads all live `AppSettings` and ambient bar preferences alongside per-Session Buddy override count.
    GetSettings,
    /// Reads recent structured log entries from the in-memory ring buffer alongside the active log path and error count.
    GetRecentLogs {
        /// Maximum number of recent log lines to return (`1..=200`, default `50`).
        limit: Option<usize>,
        /// Optional severity filter (`error`, `warn`, or `info`).
        level: Option<LogLevel>,
    },
    /// Updates and persists one or more `AppSettings` or ambient bar preferences live across all windows.
    UpdateSettings {
        /// Optional Theme Preset update.
        theme_preset: Option<ThemePreset>,
        /// Optional saved custom palette ID overriding `theme_preset`.
        custom_palette_id: Option<String>,
        /// Optional custom Needs-Attention highlight color update (explicit RGB or reset to palette default).
        attention_color: Option<AttentionColorUpdate>,
        /// Optional workspace-wide Buddy Icon Pack update.
        icon_pack: Option<IconPackId>,
        /// Optional workspace-wide saved custom Buddy character update (`Some(Some(id))` activates, `Some(None)` clears).
        custom_buddy_id: Option<Option<String>>,
        /// When `true`, clears all per-Session Buddy sprite overrides so every Session uses the active Icon Pack or custom Buddy.
        apply_to_all: bool,
        /// Optional inline Sidebar Buddy sprite visibility update.
        show_inline_buddies: Option<bool>,
        /// Optional persisted default Left Sessions Sidebar mode (`Expanded` or `Condensed`).
        default_sidebar_mode: Option<DefaultSidebarMode>,
        /// Optional terminal monospace font size in logical pixels (`9..=28`).
        terminal_font_size_px: Option<u8>,
        /// Optional top-middle ambient visualization bar visibility.
        ambient_visible: Option<bool>,
        /// Optional ambient visualization preset selection.
        ambient_preset: Option<AmbientPreset>,
        /// Optional saved custom ambient slug overriding `ambient_preset`.
        custom_ambient_id: Option<String>,
        /// Optional opt-in flag passing skip-permissions flags to supported coding agents on launch.
        dangerously_skip_permissions: Option<bool>,
        /// Optional flag gating interactive UI Session closes behind a confirmation dialog.
        confirm_close_session: Option<bool>,
        /// Optional flag enabling or disabling OwO Mux's macOS Keep Alive ("caffeine") assertion.
        keep_alive_enabled: Option<bool>,
        /// Optional flag enabling or disabling developer Debug Mode (F3 performance HUD and benchmarks; off by default).
        debug_mode: Option<bool>,
        /// Optional toast notification and macOS Bell preference updates.
        notifications: NotificationSettingsUpdate,
        /// Optional Bottom Status Bar visibility and per-segment toggle updates.
        status_bar: StatusBarSettingsUpdate,
        /// Optional nested Ghostty-compatible terminal typography, palette, cursor, layout, and input patch.
        terminal: Box<TerminalSettingsUpdate>,
        /// When `true`, resets all terminal settings to defaults before applying any sibling `terminal` or `terminal_font_size_px` fields.
        reset_terminal_defaults: bool,
        /// Optional `OwO Speak` Dictation Context Tile mode (`Hidden` disables the tile, `Auto` re-enables it).
        speak_tab_mode: Option<SpeakTabMode>,
        /// Optional flag hiding (`true`) or showing (`false`) the `OwO Control` Context Tile.
        control_tile_hidden: Option<bool>,
        /// Optional unlocked local Buddy pack ID applied workspace-wide (resolved by ID, never by path).
        local_buddy_pack: Option<String>,
    },
    /// Persists a validated remote SSH Host into `mux.toml` and hot-registers it.
    AddRemoteHost {
        /// Validated remote Host config (ID, label, SSH alias, `tmux` session, default working directory).
        config: RemoteHostConfig,
    },
    /// Removes a configured remote SSH Host from `mux.toml` and detaches its Sessions (wire requires `confirm: true`).
    RemoveRemoteHost {
        /// Remote Host ID to remove.
        host_id: HostId,
    },
    /// Installs or uninstalls a first-party sibling add-on in the background (uninstall requires `confirm: true`).
    /// On success replies `started` at once; callers poll `installed_addons` in `get_settings` for the outcome.
    ManageAddon {
        /// Allowlisted add-on ID.
        addon: OwOAddonId,
        /// Install or uninstall.
        action: AddonLifecycleAction,
    },
    /// Lists all 11 built-in 16-color terminal palette presets alongside the active preset slug.
    ListTerminalThemes,
    /// Imports a Ghostty configuration from a file path, inline text, or standard macOS discovery paths (optionally dry-run).
    ImportGhosttyConfig {
        /// Optional explicit path to a Ghostty config file (mutually exclusive with `content`).
        path: Option<String>,
        /// Optional inline Ghostty config text (mutually exclusive with `path`).
        content: Option<String>,
        /// When `true`, parses and previews changes without mutating live preferences.
        dry_run: bool,
    },
    /// Enqueues a bottom-right toast notification and optional Bell alert honoring `NotificationSettings`.
    SendToast {
        /// Visual and Bell notification category (`Info`, `NeedsAttention`, `Error`, `Success`).
        kind: ToastKind,
        /// Non-empty toast heading.
        title: String,
        /// Optional detail body line.
        body: Option<String>,
        /// Optional target Session ID focused when clicking the toast body.
        session_id: Option<SessionId>,
        /// Optional action button target (for example `OpenSettings`).
        action: Option<ToastActionRequest>,
        /// Optional custom action button label (defaults to `"Configure"` for `OpenSettings`).
        action_label: Option<String>,
    },
    /// Dismisses one toast by `toast_id` or clears all active toasts when omitted.
    DismissToasts {
        /// Optional target toast ID; when `None`, clears all active toasts.
        toast_id: Option<ToastId>,
    },
    /// Navigates cockpit UI overlays, modals, popovers, Sidebar mode, right-drawer tab, or the Settings Session.
    NavigateUi {
        /// Validated UI navigation target and action.
        target: UiNavigationTarget,
    },
    /// Toggles or explicitly sets the Minecraft F3-style Debug HUD overlay (requires `debug_mode == true`).
    ToggleDebugHud {
        /// Optional explicit visibility (`None` toggles, `Some(true)` opens, `Some(false)` closes).
        open: Option<bool>,
    },
    /// Runs the repeatable 4-workload in-app performance benchmark suite and returns structured JSON metrics (requires `debug_mode == true`).
    RunDebugBenchmark,
    /// Captures a PNG screenshot of the main cockpit or Settings macOS window client-side via `screencapture -l <window_id>`.
    CaptureScreenshot {
        /// Target macOS window (`Main` or `Settings`).
        window: ScreenshotWindow,
        /// When `true` and targeting `Settings` while closed, opens Settings before capturing.
        open: bool,
        /// Optional explicit output PNG path (defaults under `~/Library/Caches/owo-mux/screenshots/`).
        output: Option<String>,
    },
    /// Lists all 5 built-in Panel slots and any registered WASM Panels with visibility metadata.
    ListPanels,
    /// Toggles visibility of a single built-in Panel slot (`sidebar`, `buddies_sliver`, `tickets`, `artifact`).
    TogglePanel {
        /// Canonical Panel slot to toggle.
        slot: PanelSlot,
    },
    /// Resets Panel layout visibility to the default preset (`Cmd+Shift+0` equivalent) and dismisses transient popovers.
    ResetLayout,
    /// Opens a local HTML/WASM artifact inside the right-drawer Artifacts tab, or an http(s) URL in the default browser (`#388`).
    OpenArtifact {
        /// HTTP(S) URL or local filesystem path to load.
        target: String,
        /// Optional display title overriding the derived artifact label.
        title: Option<String>,
    },
    /// Tears down the active Artifact `WKWebView` and loopback asset server cleanly.
    CloseArtifact,
    /// Focuses the `owo ui` webview Session for `target`, creating it when none is open.
    OpenUiSurface {
        /// Allowlisted surface plus optional validated deep-link route.
        target: OwOUiWebViewTarget,
    },
    /// Opens or focuses a multi-tool workspace suite inside a named sidebar folder (`#698`).
    OpenSuite {
        /// Canonical suite slug (`game`, `hardware`, `print`, or user `[suites.<slug>]`).
        suite: String,
        /// Optional working directory bound to the suite's Driver Terminal and Browser sessions.
        workspace: Option<String>,
        /// Optional sidebar folder name override (defaults to the suite's configured `folder_name`).
        folder_name: Option<String>,
    },
    /// Closes hosted `owo-ui://` WebView surface(s), or closes all UI surfaces/artifact tabs and hides GPUI windows without quitting.
    CloseUiSurface {
        /// Optional validated `surfaceId` slug to close (`None` when `all == true`).
        surface: Option<String>,
        /// When `true`, closes all hosted `owo-ui://` WebViews, artifact tabs, secondary GPUI windows, and hides the main window without quitting.
        all: bool,
    },
    /// Closes the active Center Stage artifact tab, or else the active webview Session (like `Cmd+W`).
    CloseCenterView,
    /// Registers a local Rust -> WASM Panel bundle and optionally opens it immediately.
    RegisterWasmPanel {
        /// Unique identifier for referencing or reloading this WASM Panel.
        id: String,
        /// Local filesystem path to the WASM artifact directory or HTML entry file.
        path: String,
        /// Optional display title shown in the Artifacts header.
        title: Option<String>,
        /// When `true`, immediately opens the registered Panel in the right drawer.
        open: bool,
    },
    /// Reloads the active Artifact Panel or a specific registered WASM Panel by ID.
    ReloadPanel {
        /// Optional registered WASM Panel ID; `None` reloads whichever Artifact is active.
        panel_id: Option<String>,
    },
    /// Applies a named layout preset and/or explicit per-Panel visibility overrides.
    SetLayout {
        /// Optional preset (`default`, `focus`, `review`) applied before individual slot overrides.
        preset: Option<LayoutPreset>,
        /// Optional explicit visibility override for the left Sidebar Panel.
        sidebar: Option<bool>,
        /// Optional explicit visibility override for inline Sidebar Buddies.
        buddies_sliver: Option<bool>,
        /// Optional explicit visibility override for the right-drawer Tickets tab.
        tickets: Option<bool>,
        /// Optional explicit visibility override for the right-drawer Artifacts tab.
        artifact: Option<bool>,
    },
    /// Switches the active color theme preset (built-in or saved custom palette) and/or applies hex color token overrides.
    SetTheme {
        /// Optional built-in theme preset applied before token overrides.
        preset: Option<ThemePreset>,
        /// Optional saved custom palette ID applied before token overrides.
        custom_palette_id: Option<String>,
        /// Optional per-token hex color overrides layered onto the resolved theme.
        overrides: ThemeOverrides,
    },
    /// Creates or updates a saved custom color palette under `assets/palettes/<id>.json`.
    CreatePalette {
        /// Validated custom palette definition to persist atomically.
        palette: CustomPaletteAsset,
        /// When `true`, immediately activates the newly created palette live across windows.
        activate: bool,
    },
    /// Lists all built-in and saved custom color palettes alongside the active selection.
    ListPalettes,
    /// Deletes a saved custom color palette from `assets/palettes/<id>.json`.
    DeletePalette {
        /// Validated custom palette slug to delete.
        id: String,
    },
    /// Creates or updates a declarative custom procedural ambient under `assets/ambients/<id>.json`.
    CreateAmbient {
        /// Validated declarative procedural ambient specification to persist atomically.
        spec: CustomAmbientSpec,
        /// When `true`, immediately activates the custom ambient and ensures the ambient bar is visible.
        activate: bool,
    },
    /// Lists all built-in and saved custom ambients alongside the active selection.
    ListAmbients,
    /// Deletes a saved custom ambient from `assets/ambients/<id>.json`.
    DeleteAmbient {
        /// Validated custom ambient slug to delete.
        id: String,
    },
    /// Creates or updates a multi-state custom Buddy character under `assets/buddies/<id>/`.
    CreateBuddySprite {
        /// Validated lowercase Buddy slug.
        id: String,
        /// Optional human-readable display label (defaults to title-cased `id`).
        label: Option<String>,
        /// Optional concise character description.
        description: Option<String>,
        /// Validated frame inputs keyed by state (`idle`, `working`, `attention`, `error`).
        states: BTreeMap<CustomBuddyState, Vec<CustomBuddyFrameInput>>,
        /// Optional target Session to immediately assign this Buddy character to.
        session_id: Option<SessionId>,
        /// When `true`, immediately applies this Buddy character workspace-wide to all Sessions.
        apply_to_all: bool,
    },
    /// Lists all saved custom Buddy characters alongside the active workspace custom Buddy.
    ListBuddySprites,
    /// Deletes a saved custom Buddy character from `assets/buddies/<id>/`.
    DeleteBuddySprite {
        /// Validated custom Buddy slug to delete.
        id: String,
    },
    /// Reads the live Keep Alive status, clamshell classification, lid-safe remote summary, popover state, and probe error.
    GetKeepAliveStatus,
    /// Toggles the unprivileged macOS Keep Alive idle-sleep assertion on or off and refreshes power telemetry.
    ToggleKeepAlive,
    /// Stages a human-gated lid-sleep override approval card when the Keep Alive state allows it.
    RequestLidSleepApproval,
    /// Sets or clears a Session's Buddy species or custom RGBA sprite.
    SetBuddySprite {
        /// Target Session whose Buddy sprite is updated.
        session_id: SessionId,
        /// Validated species, custom RGBA bitmap, or clear directive.
        sprite: BuddySpriteCommand,
    },
    /// Sets or clears the short text note displayed alongside a Session's Buddy.
    SetBuddyNote {
        /// Target Session whose Buddy note is updated.
        session_id: SessionId,
        /// Non-empty note text to set, or `None` to clear the note.
        note: Option<String>,
    },
    /// Lists open Sessions, optionally filtered by Host ID and/or lifecycle status.
    ListSessions {
        /// Optional Host ID filter.
        host_id: Option<HostId>,
        /// Optional lifecycle status filter.
        status: Option<SessionStatus>,
    },
    /// Returns full metadata and status for a single Session by ID.
    GetSessionStatus {
        /// Target Session ID to query.
        session_id: SessionId,
    },
    /// Registers or idempotently updates a generic external desktop app or headless `owo ui` surface Session, or adopts an existing PTY Session in-place.
    RegisterExternalAppSession {
        /// Display title rendered on the Sidebar Session card.
        title: String,
        /// Optional macOS bundle identifier (`com.example.tool`).
        bundle_id: Option<String>,
        /// Optional desktop application display name.
        app_name: Option<String>,
        /// Optional positive OS process identifier (`> 0`).
        pid: Option<u32>,
        /// Optional headless `owo ui` surface target (`<surface>[/<path>]`), mutually exclusive with native targets.
        surface: Option<OwOUiWebViewTarget>,
        /// Optional per-window discriminator key for multi-window apps sharing the same PID/bundle_id/app_name.
        window_key: Option<String>,
        /// Optional Sidebar folder ID or display name (created if absent).
        folder: Option<String>,
        /// Optional existing Session ID to adopt in-place instead of creating a new Sidebar row.
        adopt_session_id: Option<SessionId>,
    },
    /// Detaches an external app from an adopted PTY Session (restoring prior title and terminal view) or closes a pure non-PTY external Session.
    ReleaseExternalAppSession {
        /// Target Session ID to release.
        session_id: SessionId,
    },
    /// Updates a Session's live status (`running|needs_attention|error|stopped`), optional custom Sidebar subtitle, and optional generic indicator (`none|recording`).
    SetSessionStatus {
        /// Target Session ID to update.
        session_id: SessionId,
        /// Next lifecycle status.
        status: SessionStatus,
        /// Optional custom subtitle (`None` leaves existing subtitle unchanged; empty string clears it).
        subtitle: Option<String>,
        /// Optional generic indicator (`None` leaves existing indicator unchanged).
        indicator: Option<SessionIndicator>,
    },
    /// Returns the live center-stage global top-left screen rectangle and visibility snapshot for `session_id`.
    GetSessionStageRect {
        /// Target Session ID to query.
        session_id: SessionId,
    },
    /// Lists declarative `[mux.apps.<id>]` external app launchers configured in `~/.config/owo/mux.toml`.
    ListConfiguredApps,
    /// Launches or focuses a configured `[mux.apps.<id>]` external app and registers/focuses its External App Session.
    LaunchConfiguredApp {
        /// Validated `[mux.apps.<id>]` identifier slug.
        app_id: String,
    },
    /// Lists declarative workspace presets stored in `~/.config/owo/workspaces/<slug>.toml`.
    ListPresets,
    /// Idempotently launches a declarative workspace preset (expanding `include`, creating missing folders/sessions).
    LaunchPreset {
        /// Validated workspace preset slug (`[a-z0-9][a-z0-9_-]*`).
        slug: String,
    },
    /// Snapshots currently open non-helper/non-webview sessions & folders into `~/.config/owo/workspaces/<slug>.toml`.
    SavePreset {
        /// Validated workspace preset slug (`[a-z0-9][a-z0-9_-]*`).
        slug: String,
        /// Optional human-readable preset label (defaults to `slug`).
        label: Option<String>,
    },
    /// Focuses a Session by stable ID or 1-based Sidebar index, optionally foregrounding the app window.
    FocusSession {
        /// Session selector (`SessionId` or 1-based Sidebar `Index`).
        target: FocusTarget,
        /// Whether to bring the macOS OwO Mux window to the foreground (defaults to `true`).
        activate: bool,
    },
    /// Cycles focus forward or backward in deterministic Sidebar order with wraparound.
    CycleSession {
        /// Wraparound direction (`Next` or `Prev`) in Sidebar order.
        direction: CycleDirection,
        /// Whether to bring the macOS OwO Mux window to the foreground (defaults to `true`).
        activate: bool,
    },
    /// Jumps focus to the next `NeedsAttention` Session, returning `focused: false` when none need attention.
    FocusNextAttention {
        /// Whether to bring the macOS OwO Mux window to the foreground (defaults to `true`).
        activate: bool,
    },
    /// Raises the macOS OwO Mux window to the foreground and focuses the active terminal pane.
    Activate,
    /// Lists cached Tickets, optionally filtered by state (`frontier`/`active`/`blocked`/`closed`) and/or repository slug.
    ListTickets {
        /// Optional Ticket state filter.
        state: Option<TicketState>,
        /// Optional `owner/repo` filter.
        repository: Option<RepoSlug>,
    },
    /// Switches the Tickets Panel filter (`all`, `current-repo`, `frontier`, `active`, or `blocked`).
    SetTicketFilter {
        /// Target Tickets Panel filter mode.
        filter: TicketFilter,
    },
    /// Focuses the live Session linked to `ticket_id`, optionally bringing the app window to the foreground.
    FocusTicket {
        /// Canonical Ticket ID (`owner/repo#number`) linked to an active Session.
        ticket_id: TicketId,
        /// Whether to bring the macOS OwO Mux window to the foreground (defaults to `true`).
        activate: bool,
    },
    /// Opens the pre-filled worktree Dispatch launcher for `ticket_id` inside the Tickets Panel.
    OpenTicketLauncher {
        /// Canonical Ticket ID (`owner/repo#number`) to load into the Dispatch launcher.
        ticket_id: TicketId,
    },
    /// Selects the target Host inside the open Dispatch launcher and recomputes its worktree preview.
    SelectLauncherHost {
        /// Registered Host ID to target in the Dispatch launcher.
        host_id: HostId,
    },
    /// Selects the coding-agent profile or CLI command inside the open Dispatch launcher and recomputes its worktree preview.
    SelectLauncherAgent {
        /// Validated agent profile ID from `[agents.*]` or executable command.
        agent: String,
    },
    /// Confirms and launches the currently open Dispatch launcher, preparing a git worktree and linked Session.
    ConfirmTicketLauncher,
    /// Closes the currently open Dispatch launcher and cancels any pending worktree launch.
    CancelTicketLauncher,
    /// Spawns a new local or remote SSH Session and focuses it.
    CreateSession {
        /// Optional target Host ID; `None` defaults to the local Host.
        host_id: Option<HostId>,
        /// Optional custom display title for the new Session.
        title: Option<String>,
        /// Optional initial working directory on the target Host.
        working_directory: Option<String>,
        /// Optional executable path to run instead of the default login shell.
        program: Option<String>,
        /// Command-line arguments forwarded to `program` or the login shell.
        args: Vec<String>,
        /// Optional `[agents.<id>]` profile identifier to launch with profile command/args/scrub_env/skip-perms.
        agent_profile: Option<String>,
        /// Optional Sidebar folder ID to place the newly spawned Session into.
        folder_id: Option<String>,
        /// Whether to bring the macOS OwO Mux window to the foreground (defaults to `true`).
        activate: bool,
    },
    /// Closes the specified Session (or the currently active Session when `session_id` is `None`).
    CloseSession {
        /// Target Session ID to close, or `None` to close the currently active Session.
        session_id: Option<SessionId>,
    },
    /// Renames an existing Session to a non-empty user-chosen title (`user_named = true`).
    RenameSession {
        /// Target Session ID to rename.
        session_id: SessionId,
        /// New display title for the Session.
        title: String,
    },
    /// Dispatches an open Ticket into a fresh git worktree Session on the chosen Host.
    DispatchTicket {
        /// Target Ticket ID (`owner/repo#number`) to dispatch.
        ticket_id: TicketId,
        /// Optional target Host ID; `None` uses the Ticket's default Host.
        host_id: Option<HostId>,
        /// Optional agent profile ID from `[agents.*]` or executable command to launch in the worktree.
        agent: Option<String>,
    },
    /// Sends text, validated special/control keys, and/or Enter to a target or active Session PTY.
    SendKeys {
        /// Target Session ID, or `None` to send to the currently active Session.
        session_id: Option<SessionId>,
        /// Raw text written to the Session PTY (optionally wrapped in bracketed paste).
        text: String,
        /// Validated special/control key names sent after `text` and before `enter`.
        keys: Vec<String>,
        /// When `true`, appends a carriage return (`\r`) after `text` and `keys`.
        enter: bool,
        /// When `true`, encodes `text` using DECSET 2004 bracketed paste framing when enabled.
        bracketed_paste: bool,
    },
    /// Reads the visible viewport or scrollback text and terminal grid dimensions for a target or active Session.
    ReadTerminal {
        /// Target Session ID, or `None` to read the currently active Session.
        session_id: Option<SessionId>,
        /// Optional number of recent scrollback + viewport lines to capture (`1..=5000`).
        scrollback_lines: Option<usize>,
        /// Optional 0-based line offset back from the most recent line (`0..=50000`).
        offset: Option<usize>,
        /// Output text format (`Plain` or `Markdown`).
        format: TerminalOutputFormat,
        /// When `true`, also copies the formatted output text to the system clipboard.
        copy_to_clipboard: bool,
    },
    /// Creates a new Sidebar Session folder, optionally wrapping an existing Session.
    CreateFolder {
        /// Optional folder display name (defaults to `"New Folder"`).
        name: Option<String>,
        /// Optional existing Session ID to move into the new folder immediately.
        session_id: Option<SessionId>,
    },
    /// Renames an existing Sidebar Session folder.
    RenameFolder {
        /// Target folder identifier.
        folder_id: String,
        /// New non-empty folder name.
        name: String,
    },
    /// Collapses or expands an existing Sidebar Session folder.
    SetFolderCollapsed {
        /// Target folder identifier.
        folder_id: String,
        /// Desired collapsed state (`true` to collapse, `false` to expand).
        collapsed: bool,
    },
    /// Moves a Session into a Sidebar folder or back to root (`folder_id: None`).
    MoveSessionToFolder {
        /// Target Session identifier.
        session_id: SessionId,
        /// Destination folder identifier, or `None` to ungroup back to root.
        folder_id: Option<String>,
    },
    /// Deletes a Sidebar folder while keeping all member Sessions open at root.
    UngroupFolder {
        /// Target folder identifier to ungroup.
        folder_id: String,
    },
    /// Closes every Session assigned to a Sidebar folder and removes the folder.
    CloseFolder {
        /// Target folder identifier to close.
        folder_id: String,
    },
    /// Reorders Sidebar Sessions and/or folders into an explicit sequence.
    ReorderSidebarItems {
        /// Optional ordered list of Session IDs to arrange in Sidebar order.
        session_ids: Option<Vec<SessionId>>,
        /// Optional ordered list of folder IDs to arrange in Sidebar order.
        folder_ids: Option<Vec<String>>,
    },
    /// Enumerates configured `[agents.<id>]` coding-agent profiles.
    ListAgentProfiles,
    /// Lists live unattached `tmux` panes discovered across Hosts.
    ListUnattachedTmuxPanes,
    /// Attaches a live unattached `tmux` pane into the Sidebar as a Session.
    AttachTmuxPane {
        /// Host identifier owning the `tmux` pane.
        host_id: HostId,
        /// Target `tmux` pane identifier (for example `%3`).
        tmux_pane_id: String,
    },
    /// Lists closed Session history entries persisted in `session-history.json`.
    ListSessionHistory,
    /// Reopens a closed Session history entry (or focuses/re-attaches a matching live pane).
    ReopenClosedSession {
        /// Optional 0-based index into `list_session_history`.
        index: Option<usize>,
        /// Optional `tmux` pane identifier to match.
        tmux_pane_id: Option<String>,
        /// Optional closed Session title to match.
        title: Option<String>,
    },
    /// Deletes a single entry from `session-history.json`.
    DeleteSessionHistoryEntry {
        /// Optional 0-based index into `list_session_history`.
        index: Option<usize>,
        /// Optional `tmux` pane identifier to match.
        tmux_pane_id: Option<String>,
        /// Optional closed Session title to match.
        title: Option<String>,
    },
    /// Clears all closed Session history entries from `session-history.json`.
    ClearSessionHistory,
    /// Closes all clearable user Sessions (excluding docked Helper and Session Tracker).
    ClearAllSessions,
    /// Deletes a saved workspace preset from `~/.config/owo/workspaces/<slug>.toml`.
    DeletePreset {
        /// Validated workspace preset slug.
        slug: String,
    },
    /// Triggers a full cockpit refresh (`Cmd+R`) and terminal redraw.
    RefreshAll,
    /// Triggers a Tickets panel refresh from GitHub / local sources.
    RefreshTickets,
    /// Triggers a discovered Artifacts panel refresh.
    RefreshArtifacts,
    /// Triggers an immediate System Monitor telemetry refresh.
    RefreshSystemMonitor,
    /// Clears scrollback and redraws the prompt on the center or docked helper terminal (`Cmd+K`).
    ClearScrollback {
        /// Target terminal pane role (`Center` or `Helper`).
        role: TerminalRoleTarget,
    },
    /// Captures visible terminal text in plain or markdown format and copies it to the clipboard.
    CopyTerminalScreen {
        /// Optional target Session ID (defaults to the active Session for `role`).
        session_id: Option<SessionId>,
        /// Target terminal pane role (`Center` or `Helper`).
        role: TerminalRoleTarget,
        /// Output format (`Plain` or `Markdown`).
        format: TerminalOutputFormat,
    },
    /// Shares the active center-stage or specified local HTML artifact as a GitHub Gist.
    ShareArtifactGist {
        /// Optional artifact file path (defaults to the active center-stage artifact).
        path: Option<String>,
        /// Optional share title override.
        title: Option<String>,
    },
    /// Opens the active center-stage or specified artifact in the default external browser.
    OpenArtifactInBrowser {
        /// Optional artifact file path (defaults to the active center-stage artifact).
        path: Option<String>,
    },
    /// Switches the center stage back to the terminal while keeping open artifact tabs.
    ShowTerminalKeepTabs,
    /// Materializes and opens a bundled sample WASM or HTML artifact.
    OpenSampleArtifact {
        /// Sample artifact kind (`Wasm` or `Html`).
        kind: SampleArtifactKind,
    },
    /// Ensures the docked OwO Helper terminal Session is running.
    EnsureHelperSession,
    /// Restarts the docked OwO Helper terminal Session cleanly.
    RestartHelperSession,
    /// Launches OwO Speak and triggers a transcript repoll.
    LaunchSpeak,
    /// Refreshes OwO Speak transcripts and snippets.
    RefreshSpeakTranscripts,
    /// Selects the active filter tab inside the OwO Speak transcripts drawer.
    SelectSpeakTab {
        /// Target OwO Speak filter tab.
        tab: SpeakTabTarget,
    },
    /// Opens a specific OwO Speak transcript detail view by ID.
    OpenSpeakTranscript {
        /// Transcript identifier to open.
        id: String,
    },
    /// Closes the currently open OwO Speak transcript detail view.
    CloseSpeakTranscript,
    /// Inserts OwO Speak transcript text into the active terminal pane.
    InsertSpeakTranscript {
        /// Optional explicit text to insert (defaults to the currently open transcript detail text).
        text: Option<String>,
        /// Optional transcript ID to resolve text from if `text` is omitted.
        id: Option<String>,
    },
    /// Selects the target Host displayed in the built-in System Monitor WebView.
    SelectSystemMonitorHost {
        /// Registered Host identifier to monitor.
        host_id: HostId,
    },
    /// Nudges the active Session's daily audit prompt when an audit pill is pending.
    NudgeDailyAudit,
    /// Lists unlocked local Buddy character packs discovered on disk.
    ListLocalBuddyPacks,
    /// Previews a built-in or saved custom ambient theme without persisting it.
    PreviewAmbient {
        /// Built-in ambient preset to preview (mutually exclusive with `custom_ambient_id`).
        preset: Option<AmbientPreset>,
        /// Saved custom ambient ID to preview (mutually exclusive with `preset`).
        custom_ambient_id: Option<String>,
    },
    /// Clears any active live ambient preview.
    ClearAmbientPreview,
    /// Cycles to the next built-in ambient preset.
    NextAmbientPreset,
    /// Cycles the cockpit panel layout state.
    CyclePanelLayout,
    /// Toggles a per-Session collapsible section inside the Tickets or Artifacts drawer.
    ToggleDrawerSection {
        /// Target drawer (`Tickets` or `Artifacts`).
        drawer: DrawerSectionTarget,
        /// Target Session ID whose drawer section should toggle.
        session_id: SessionId,
    },
    /// Dismisses the active ticket dispatch notice banner in the Tickets drawer.
    DismissTicketDispatchNotice,
    /// Stages a `prompt-user` Micro-Approval Card requesting to enable `allow_orchestrate`.
    RequestOrchestrate {
        /// Optional human-readable justification displayed in the Micro-Approval Card.
        reason: Option<String>,
    },
    /// Read-only status query for a staged Micro-Approval Card (`can_agent_self_approve: false`).
    GetApproval {
        /// Approval card identifier (`apr_<hex>`).
        approval_id: String,
    },
    /// Navigates the unified Browser (`WKWebView`) session to a validated URL, `owo-ui://`/`owo-mux://` surface, or local HTML/WASM path.
    BrowserNavigate {
        /// Validated URL (`http://`, `https://`, `owo-ui://`, `owo-mux://`, `owo-artifact://`, `about:blank`) or local path.
        url: String,
        /// Optional display title overriding the derived Browser header title.
        title: Option<String>,
    },
    /// Reloads the active Browser (`WKWebView`) session.
    BrowserReload,
    /// Navigates backward in the active Browser (`WKWebView`) session history.
    BrowserBack,
    /// Navigates forward in the active Browser (`WKWebView`) session history.
    BrowserForward,
    /// Dispatches a click inside the active Browser (`WKWebView`) by CSS selector or viewport `(x, y)` coordinates.
    BrowserClick {
        /// Optional CSS selector identifying the element to click.
        selector: Option<String>,
        /// Optional viewport horizontal coordinate in logical pixels.
        x: Option<i64>,
        /// Optional viewport vertical coordinate in logical pixels.
        y: Option<i64>,
    },
    /// Types text into the focused element or target CSS selector inside the active Browser (`WKWebView`).
    BrowserType {
        /// Text to insert into the focused or targeted input element.
        text: String,
        /// Optional CSS selector to focus before typing.
        selector: Option<String>,
    },
    /// Dispatches a keyboard key press (`keydown` + `keyup`) inside the active Browser (`WKWebView`).
    BrowserKey {
        /// DOM `KeyboardEvent.code` or key name (for example `"Enter"`, `"Space"`, `"ArrowRight"`).
        code: String,
        /// Optional hold duration in milliseconds before `keyup` (`0..=10_000`).
        duration_ms: Option<u64>,
    },
    /// Scrolls the active Browser (`WKWebView`) viewport or a targeted scrollable element.
    BrowserScroll {
        /// Horizontal scroll delta in pixels.
        delta_x: i64,
        /// Vertical scroll delta in pixels.
        delta_y: i64,
        /// Optional CSS selector for a scrollable container (defaults to `window`).
        selector: Option<String>,
    },
    /// Captures a live PNG screenshot of the active Browser (`WKWebView`) viewport via native `WKWebView.takeSnapshot`.
    BrowserScreenshot {
        /// Optional explicit output PNG path (defaults under `~/Library/Caches/owo-mux/screenshots/`).
        output: Option<String>,
    },
    /// Returns a structured DOM/text snapshot of the active Browser (`WKWebView`) document.
    BrowserDomSnapshot {
        /// Optional character budget capping returned text/DOM snapshot (`1..=262_144`).
        max_chars: Option<usize>,
    },
    /// Returns buffered console entries (`log`, `info`, `warn`, `error`, `debug`) captured from the active Browser (`WKWebView`).
    BrowserConsoleLogs {
        /// Optional severity filter (`log`, `info`, `warn`, `error`, or `debug`).
        level: Option<String>,
        /// When `true`, clears buffered console entries after reading.
        clear: bool,
    },
    /// Returns buffered `fetch`/`XMLHttpRequest` network entries captured from the active Browser (`WKWebView`).
    BrowserNetworkLog {
        /// When `true`, clears buffered network entries after reading.
        clear: bool,
    },
    /// Evaluates a controlled JavaScript expression in the active Browser (`WKWebView`) and returns its JSON-serialized value.
    BrowserEvalJs {
        /// JavaScript expression or async body to evaluate in the active document.
        expr: String,
    },
    /// Cleanly quits the running OwO Mux desktop application and unlinks `control.sock`.
    Quit,
}

impl ControlCommand {
    /// Returns the capability tier required to execute this command.
    pub const fn tier(&self) -> CapabilityTier {
        match self {
            Self::GetState
            | Self::GetSettings
            | Self::GetRecentLogs { .. }
            | Self::ListTerminalThemes
            | Self::ListPanels
            | Self::GetKeepAliveStatus
            | Self::ListSessions { .. }
            | Self::GetSessionStatus { .. }
            | Self::GetSessionStageRect { .. }
            | Self::ListConfiguredApps
            | Self::ListPresets
            | Self::ListAgentProfiles
            | Self::ListUnattachedTmuxPanes
            | Self::ListSessionHistory
            | Self::ListLocalBuddyPacks
            | Self::RefreshSpeakTranscripts
            | Self::FocusSession { .. }
            | Self::CycleSession { .. }
            | Self::FocusNextAttention { .. }
            | Self::Activate
            | Self::ListTickets { .. }
            | Self::FocusTicket { .. }
            | Self::GetApproval { .. }
            | Self::ListPalettes
            | Self::ListAmbients
            | Self::ListBuddySprites
            | Self::BrowserDomSnapshot { .. }
            | Self::BrowserConsoleLogs { .. }
            | Self::BrowserNetworkLog { .. } => CapabilityTier::Read,
            Self::UpdateSettings {
                dangerously_skip_permissions: Some(_),
                ..
            } => CapabilityTier::Orchestrate,
            Self::UpdateSettings {
                dangerously_skip_permissions: None,
                ..
            }
            | Self::ImportGhosttyConfig { .. }
            | Self::SendToast { .. }
            | Self::DismissToasts { .. }
            | Self::NavigateUi { .. }
            | Self::TogglePanel { .. }
            | Self::ResetLayout
            | Self::OpenArtifact { .. }
            | Self::CloseArtifact
            | Self::OpenArtifactInBrowser { .. }
            | Self::ShowTerminalKeepTabs
            | Self::OpenSampleArtifact { .. }
            | Self::OpenUiSurface { .. }
            | Self::CloseUiSurface { .. }
            | Self::CloseCenterView
            | Self::RegisterWasmPanel { .. }
            | Self::ReloadPanel { .. }
            | Self::SetLayout { .. }
            | Self::SetTheme { .. }
            | Self::ToggleKeepAlive
            | Self::RequestLidSleepApproval
            | Self::SetTicketFilter { .. }
            | Self::SetBuddySprite { .. }
            | Self::SetBuddyNote { .. }
            | Self::RenameSession { .. }
            | Self::CreateFolder { .. }
            | Self::RenameFolder { .. }
            | Self::SetFolderCollapsed { .. }
            | Self::MoveSessionToFolder { .. }
            | Self::UngroupFolder { .. }
            | Self::ReorderSidebarItems { .. }
            | Self::DeleteSessionHistoryEntry { .. }
            | Self::ClearSessionHistory
            | Self::DeletePreset { .. }
            | Self::RefreshAll
            | Self::RefreshTickets
            | Self::RefreshArtifacts
            | Self::RefreshSystemMonitor
            | Self::LaunchSpeak
            | Self::SelectSpeakTab { .. }
            | Self::OpenSpeakTranscript { .. }
            | Self::CloseSpeakTranscript
            | Self::SelectSystemMonitorHost { .. }
            | Self::PreviewAmbient { .. }
            | Self::ClearAmbientPreview
            | Self::NextAmbientPreset
            | Self::CyclePanelLayout
            | Self::ToggleDrawerSection { .. }
            | Self::DismissTicketDispatchNotice
            | Self::RegisterExternalAppSession { .. }
            | Self::ReleaseExternalAppSession { .. }
            | Self::SetSessionStatus { .. }
            | Self::CreatePalette { .. }
            | Self::DeletePalette { .. }
            | Self::CreateAmbient { .. }
            | Self::DeleteAmbient { .. }
            | Self::CreateBuddySprite { .. }
            | Self::DeleteBuddySprite { .. }
            | Self::SavePreset { .. }
            | Self::ToggleDebugHud { .. }
            | Self::RunDebugBenchmark
            | Self::BrowserNavigate { .. }
            | Self::BrowserReload
            | Self::BrowserBack
            | Self::BrowserForward => CapabilityTier::Customize,
            Self::CreateSession { .. }
            | Self::CloseSession { .. }
            | Self::CloseFolder { .. }
            | Self::AttachTmuxPane { .. }
            | Self::ReopenClosedSession { .. }
            | Self::ClearAllSessions
            | Self::ClearScrollback { .. }
            | Self::CopyTerminalScreen { .. }
            | Self::ShareArtifactGist { .. }
            | Self::EnsureHelperSession
            | Self::RestartHelperSession
            | Self::InsertSpeakTranscript { .. }
            | Self::NudgeDailyAudit
            | Self::DispatchTicket { .. }
            | Self::OpenTicketLauncher { .. }
            | Self::SelectLauncherHost { .. }
            | Self::SelectLauncherAgent { .. }
            | Self::ConfirmTicketLauncher
            | Self::CancelTicketLauncher
            | Self::SendKeys { .. }
            | Self::ReadTerminal { .. }
            | Self::CaptureScreenshot { .. }
            | Self::LaunchConfiguredApp { .. }
            | Self::LaunchPreset { .. }
            | Self::OpenSuite { .. }
            | Self::AddRemoteHost { .. }
            | Self::RemoveRemoteHost { .. }
            | Self::ManageAddon { .. }
            | Self::RequestOrchestrate { .. }
            | Self::BrowserClick { .. }
            | Self::BrowserType { .. }
            | Self::BrowserKey { .. }
            | Self::BrowserScroll { .. }
            | Self::BrowserScreenshot { .. }
            | Self::BrowserEvalJs { .. }
            | Self::Quit => CapabilityTier::Orchestrate,
        }
    }

    /// Returns the canonical MCP tool name for this command.
    pub const fn tool_name(&self) -> &'static str {
        match self {
            Self::GetState => "get_state",
            Self::GetSettings => "get_settings",
            Self::GetRecentLogs { .. } => "get_recent_logs",
            Self::UpdateSettings { .. } => "update_settings",
            Self::AddRemoteHost { .. } => "add_remote_host",
            Self::RemoveRemoteHost { .. } => "remove_remote_host",
            Self::ManageAddon { .. } => "manage_addon",
            Self::ListTerminalThemes => "list_terminal_themes",
            Self::ImportGhosttyConfig { .. } => "import_ghostty_config",
            Self::SendToast { .. } => "send_toast",
            Self::DismissToasts { .. } => "dismiss_toasts",
            Self::NavigateUi { .. } => "navigate_ui",
            Self::ToggleDebugHud { .. } => "toggle_debug_hud",
            Self::RunDebugBenchmark => "run_debug_benchmark",
            Self::CaptureScreenshot { .. } => "capture_screenshot",
            Self::ListPanels => "list_panels",
            Self::TogglePanel { .. } => "toggle_panel",
            Self::ResetLayout => "reset_layout",
            Self::OpenArtifact { .. } => "open_artifact",
            Self::CloseArtifact => "close_artifact",
            Self::OpenUiSurface { .. } => "open_ui_surface",
            Self::OpenSuite { .. } => "open_suite",
            Self::CloseUiSurface { .. } => "close_ui_surface",
            Self::CloseCenterView => "close_center_view",
            Self::RegisterWasmPanel { .. } => "register_wasm_panel",
            Self::ReloadPanel { .. } => "reload_panel",
            Self::SetLayout { .. } => "set_layout",
            Self::SetTheme { .. } => "set_theme",
            Self::GetKeepAliveStatus => "get_keep_alive_status",
            Self::ToggleKeepAlive => "toggle_keep_alive",
            Self::RequestLidSleepApproval => "request_lid_sleep_approval",
            Self::SetBuddySprite { .. } => "set_buddy_sprite",
            Self::SetBuddyNote { .. } => "set_buddy_note",
            Self::RenameSession { .. } => "rename_session",
            Self::CreatePalette { .. } => "create_palette",
            Self::ListPalettes => "list_palettes",
            Self::DeletePalette { .. } => "delete_palette",
            Self::CreateAmbient { .. } => "create_ambient",
            Self::ListAmbients => "list_ambients",
            Self::DeleteAmbient { .. } => "delete_ambient",
            Self::CreateBuddySprite { .. } => "create_buddy_sprite",
            Self::ListBuddySprites => "list_buddy_sprites",
            Self::DeleteBuddySprite { .. } => "delete_buddy_sprite",
            Self::ListSessions { .. } => "list_sessions",
            Self::GetSessionStatus { .. } => "get_session_status",
            Self::RegisterExternalAppSession { .. } => "register_external_app_session",
            Self::ReleaseExternalAppSession { .. } => "release_external_app_session",
            Self::SetSessionStatus { .. } => "set_session_status",
            Self::GetSessionStageRect { .. } => "get_session_stage_rect",
            Self::ListConfiguredApps => "list_configured_apps",
            Self::LaunchConfiguredApp { .. } => "launch_configured_app",
            Self::ListPresets => "list_presets",
            Self::LaunchPreset { .. } => "launch_preset",
            Self::SavePreset { .. } => "save_preset",
            Self::FocusSession { .. } => "focus_session",
            Self::CycleSession { .. } => "cycle_session",
            Self::FocusNextAttention { .. } => "focus_next_attention",
            Self::Activate => "activate",
            Self::ListTickets { .. } => "list_tickets",
            Self::SetTicketFilter { .. } => "set_ticket_filter",
            Self::FocusTicket { .. } => "focus_ticket",
            Self::OpenTicketLauncher { .. } => "open_ticket_launcher",
            Self::SelectLauncherHost { .. } => "select_launcher_host",
            Self::SelectLauncherAgent { .. } => "select_launcher_agent",
            Self::ConfirmTicketLauncher => "confirm_ticket_launcher",
            Self::CancelTicketLauncher => "cancel_ticket_launcher",
            Self::CreateSession { .. } => "create_session",
            Self::CloseSession { .. } => "close_session",
            Self::DispatchTicket { .. } => "dispatch_ticket",
            Self::SendKeys { .. } => "send_keys",
            Self::ReadTerminal { .. } => "read_terminal",
            Self::CreateFolder { .. } => "create_folder",
            Self::RenameFolder { .. } => "rename_folder",
            Self::SetFolderCollapsed { .. } => "set_folder_collapsed",
            Self::MoveSessionToFolder { .. } => "move_session_to_folder",
            Self::UngroupFolder { .. } => "ungroup_folder",
            Self::CloseFolder { .. } => "close_folder",
            Self::ReorderSidebarItems { .. } => "reorder_sidebar_items",
            Self::ListAgentProfiles => "list_agent_profiles",
            Self::ListUnattachedTmuxPanes => "list_unattached_tmux_panes",
            Self::AttachTmuxPane { .. } => "attach_tmux_pane",
            Self::ListSessionHistory => "list_session_history",
            Self::ReopenClosedSession { .. } => "reopen_closed_session",
            Self::DeleteSessionHistoryEntry { .. } => "delete_session_history_entry",
            Self::ClearSessionHistory => "clear_session_history",
            Self::ClearAllSessions => "clear_all_sessions",
            Self::DeletePreset { .. } => "delete_preset",
            Self::RefreshAll => "refresh_all",
            Self::RefreshTickets => "refresh_tickets",
            Self::RefreshArtifacts => "refresh_artifacts",
            Self::RefreshSystemMonitor => "refresh_system_monitor",
            Self::ClearScrollback { .. } => "clear_scrollback",
            Self::CopyTerminalScreen { .. } => "copy_terminal_screen",
            Self::ShareArtifactGist { .. } => "share_artifact_gist",
            Self::OpenArtifactInBrowser { .. } => "open_artifact_in_browser",
            Self::ShowTerminalKeepTabs => "show_terminal_keep_tabs",
            Self::OpenSampleArtifact { .. } => "open_sample_artifact",
            Self::EnsureHelperSession => "ensure_helper_session",
            Self::RestartHelperSession => "restart_helper_session",
            Self::LaunchSpeak => "launch_speak",
            Self::RefreshSpeakTranscripts => "refresh_speak_transcripts",
            Self::SelectSpeakTab { .. } => "select_speak_tab",
            Self::OpenSpeakTranscript { .. } => "open_speak_transcript",
            Self::CloseSpeakTranscript => "close_speak_transcript",
            Self::InsertSpeakTranscript { .. } => "insert_speak_transcript",
            Self::SelectSystemMonitorHost { .. } => "select_system_monitor_host",
            Self::NudgeDailyAudit => "nudge_daily_audit",
            Self::ListLocalBuddyPacks => "list_local_buddy_packs",
            Self::PreviewAmbient { .. } => "preview_ambient",
            Self::ClearAmbientPreview => "clear_ambient_preview",
            Self::NextAmbientPreset => "next_ambient_preset",
            Self::CyclePanelLayout => "cycle_panel_layout",
            Self::ToggleDrawerSection { .. } => "toggle_drawer_section",
            Self::DismissTicketDispatchNotice => "dismiss_ticket_dispatch_notice",
            Self::RequestOrchestrate { .. } => "request_orchestrate",
            Self::GetApproval { .. } => "get_approval",
            Self::BrowserNavigate { .. } => "browser.navigate",
            Self::BrowserReload => "browser.reload",
            Self::BrowserBack => "browser.back",
            Self::BrowserForward => "browser.forward",
            Self::BrowserClick { .. } => "browser.click",
            Self::BrowserType { .. } => "browser.type",
            Self::BrowserKey { .. } => "browser.key",
            Self::BrowserScroll { .. } => "browser.scroll",
            Self::BrowserScreenshot { .. } => "browser.screenshot",
            Self::BrowserDomSnapshot { .. } => "browser.dom_snapshot",
            Self::BrowserConsoleLogs { .. } => "browser.console_logs",
            Self::BrowserNetworkLog { .. } => "browser.network_log",
            Self::BrowserEvalJs { .. } => "browser.eval_js",
            Self::Quit => "quit",
        }
    }

    /// Returns the Pillar 5 canonical MCP wire name (`owo_mux_<action>`) for this command.
    pub fn mcp_tool_name(&self) -> String {
        canonical_mcp_tool_name(self.tool_name())
    }

    /// Validates an MCP tool name and JSON arguments into a typed `ControlCommand` (`PROG-064`).
    pub fn from_tool_call(name: &str, arguments: &JsonValue) -> Result<Self, ControlError> {
        let canonical = strip_mcp_tool_prefix(name);
        let empty = BTreeMap::new();
        let args = match arguments {
            JsonValue::Null => &empty,
            JsonValue::Object(map) => map,
            _ => {
                return Err(ControlError::InvalidParams {
                    tool: name.into(),
                    message: "arguments must be a JSON object".into(),
                });
            }
        };

        match canonical {
            "get_state" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::GetState)
            }
            "get_settings" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::GetSettings)
            }
            "get_recent_logs" => {
                reject_unknown_keys(name, args, &["limit", "level"])?;
                let limit = match args.get("limit") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::Integer(n)) if *n >= 1 => {
                        Some((*n as usize).min(RECENT_LOG_CAPACITY))
                    }
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "`limit` must be a positive integer".into(),
                        });
                    }
                };
                let level = match args.get("level") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::String(raw)) => match crate::parse_log_level(raw) {
                        Some(parsed) => Some(parsed),
                        None => {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message: "`level` must be one of `trace`, `debug`, `info`, `warn`, `error`, or `off`"
                                    .into(),
                            });
                        }
                    },
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "`level` must be a string".into(),
                        });
                    }
                };
                Ok(Self::GetRecentLogs { limit, level })
            }
            "update_settings" => {
                reject_unknown_keys(
                    name,
                    args,
                    &[
                        "theme_preset",
                        "attention_color",
                        "icon_pack",
                        "custom_buddy_id",
                        "apply_to_all",
                        "show_inline_buddies",
                        "default_sidebar_mode",
                        "terminal_font_size_px",
                        "ambient_visible",
                        "ambient_preset",
                        "dangerously_skip_permissions",
                        "confirm_close_session",
                        "keep_alive_enabled",
                        "debug_mode",
                        "toast_enabled",
                        "bell_enabled",
                        "auto_dismiss",
                        "auto_dismiss_secs",
                        "notify_on_attention",
                        "notify_on_error",
                        "notify_on_info",
                        "toast_info_color",
                        "toast_attention_color",
                        "toast_error_color",
                        "toast_success_color",
                        "status_bar",
                        "status_bar_visible",
                        "status_bar_show_context_window",
                        "status_bar_show_5h_quota",
                        "status_bar_show_7d_quota",
                        "status_bar_show_pace",
                        "status_bar_show_subagents",
                        "status_bar_show_folder",
                        "status_bar_show_audit_button",
                        "status_bar_show_system_summary",
                        "terminal",
                        "reset_terminal_defaults",
                        "speak_tab_mode",
                        "control_tile_hidden",
                        "local_buddy_pack",
                    ],
                )?;
                let (theme_preset, custom_palette_id) =
                    match optional_non_empty_string(name, args, "theme_preset")? {
                        None => (None, None),
                        Some(raw) => parse_theme_or_custom_palette_arg(name, &raw)?,
                    };
                let attention_color = match args.get("attention_color") {
                    None => None,
                    Some(JsonValue::Null) => Some(AttentionColorUpdate::Default),
                    Some(JsonValue::String(raw)) => Some(parse_attention_color_spec(name, raw)?),
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message:
                                "`attention_color` must be a #RRGGBB/swatch/default string or null"
                                    .into(),
                        });
                    }
                };
                let icon_pack = optional_non_empty_string(name, args, "icon_pack")?
                    .map(|raw| {
                        IconPackId::parse(&raw).map_err(|err| ControlError::InvalidParams {
                            tool: name.into(),
                            message: err.to_string(),
                        })
                    })
                    .transpose()?;
                let custom_buddy_id = match args.get("custom_buddy_id") {
                    None => None,
                    Some(JsonValue::Null) => Some(None),
                    Some(JsonValue::String(raw)) => {
                        let trimmed = raw.trim();
                        if trimmed.eq_ignore_ascii_case("none")
                            || trimmed.eq_ignore_ascii_case("default")
                            || trimmed.is_empty()
                        {
                            Some(None)
                        } else {
                            let stripped = trimmed.strip_prefix("custom:").unwrap_or(trimmed);
                            let id = validate_asset_id(stripped).map_err(|err| {
                                ControlError::InvalidParams {
                                    tool: name.into(),
                                    message: err.to_string(),
                                }
                            })?;
                            Some(Some(id))
                        }
                    }
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "`custom_buddy_id` must be a valid slug string or null".into(),
                        });
                    }
                };
                let apply_to_all = optional_bool(name, args, "apply_to_all")?.unwrap_or(false);
                let show_inline_buddies = optional_bool(name, args, "show_inline_buddies")?;
                let default_sidebar_mode =
                    optional_non_empty_string(name, args, "default_sidebar_mode")?
                        .map(|raw| parse_default_sidebar_mode_arg(name, &raw))
                        .transpose()?;
                let terminal_font_size_px = match args.get("terminal_font_size_px") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::Integer(num)) => {
                        Some(parse_terminal_font_size_f64(name, *num as f64)?)
                    }
                    Some(JsonValue::Float(num)) => Some(parse_terminal_font_size_f64(name, *num)?),
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "`terminal_font_size_px` must be a number in 9..=28".into(),
                        });
                    }
                };
                let ambient_visible = optional_bool(name, args, "ambient_visible")?;
                let (ambient_preset, custom_ambient_id) =
                    match optional_non_empty_string(name, args, "ambient_preset")? {
                        None => (None, None),
                        Some(raw) => parse_ambient_or_custom_arg(name, &raw)?,
                    };
                let dangerously_skip_permissions =
                    optional_bool(name, args, "dangerously_skip_permissions")?;
                let confirm_close_session = optional_bool(name, args, "confirm_close_session")?;
                let keep_alive_enabled = optional_bool(name, args, "keep_alive_enabled")?;
                let debug_mode = optional_bool(name, args, "debug_mode")?;
                let toast_enabled = optional_bool(name, args, "toast_enabled")?;
                let bell_enabled = optional_bool(name, args, "bell_enabled")?;
                let auto_dismiss = optional_bool(name, args, "auto_dismiss")?;
                let auto_dismiss_secs = match args.get("auto_dismiss_secs") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::Integer(num)) => {
                        Some(parse_toast_auto_dismiss_secs_f64(name, *num as f64)?)
                    }
                    Some(JsonValue::Float(num)) => {
                        Some(parse_toast_auto_dismiss_secs_f64(name, *num)?)
                    }
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "`auto_dismiss_secs` must be a number in 2..=60".into(),
                        });
                    }
                };
                let notify_on_attention = optional_bool(name, args, "notify_on_attention")?;
                let notify_on_error = optional_bool(name, args, "notify_on_error")?;
                let notify_on_info = optional_bool(name, args, "notify_on_info")?;
                let toast_info_color = optional_color_update(name, args, "toast_info_color")?;
                let toast_attention_color =
                    optional_color_update(name, args, "toast_attention_color")?;
                let toast_error_color = optional_color_update(name, args, "toast_error_color")?;
                let toast_success_color = optional_color_update(name, args, "toast_success_color")?;
                let notifications = NotificationSettingsUpdate {
                    toast_enabled,
                    bell_enabled,
                    auto_dismiss,
                    auto_dismiss_secs,
                    notify_on_attention,
                    notify_on_error,
                    notify_on_info,
                    toast_info_color,
                    toast_attention_color,
                    toast_error_color,
                    toast_success_color,
                };
                let status_bar = parse_status_bar_settings_update(name, args)?;
                let reset_terminal_defaults =
                    optional_bool(name, args, "reset_terminal_defaults")?.unwrap_or(false);
                let (terminal, nested_terminal_has_font_size) = match args.get("terminal") {
                    None | Some(JsonValue::Null) => (TerminalSettingsUpdate::default(), false),
                    Some(JsonValue::Object(map)) => {
                        let has_font_size = map.contains_key("font_size_px");
                        (
                            parse_terminal_settings_update_strict(name, map)?,
                            has_font_size,
                        )
                    }
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "`terminal` must be a JSON object or null".into(),
                        });
                    }
                };
                let speak_tab_mode = optional_non_empty_string(name, args, "speak_tab_mode")?
                    .map(|raw| {
                        SpeakTabMode::parse(&raw).map_err(|err| ControlError::InvalidParams {
                            tool: name.into(),
                            message: err.to_string(),
                        })
                    })
                    .transpose()?;
                let control_tile_hidden = optional_bool(name, args, "control_tile_hidden")?;
                let local_buddy_pack = optional_non_empty_string(name, args, "local_buddy_pack")?
                    .map(|raw| {
                        validate_asset_id(&raw).map_err(|err| ControlError::InvalidParams {
                            tool: name.into(),
                            message: err.to_string(),
                        })
                    })
                    .transpose()?;
                if local_buddy_pack.is_some() && matches!(custom_buddy_id, Some(Some(_))) {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "cannot specify both `custom_buddy_id` and `local_buddy_pack`"
                            .into(),
                    });
                }
                if terminal_font_size_px.is_some() && nested_terminal_has_font_size {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "cannot specify both `terminal_font_size_px` and `terminal.font_size_px`"
                            .into(),
                    });
                }

                if theme_preset.is_none()
                    && custom_palette_id.is_none()
                    && attention_color.is_none()
                    && icon_pack.is_none()
                    && custom_buddy_id.is_none()
                    && !apply_to_all
                    && show_inline_buddies.is_none()
                    && default_sidebar_mode.is_none()
                    && terminal_font_size_px.is_none()
                    && ambient_visible.is_none()
                    && ambient_preset.is_none()
                    && custom_ambient_id.is_none()
                    && dangerously_skip_permissions.is_none()
                    && confirm_close_session.is_none()
                    && keep_alive_enabled.is_none()
                    && debug_mode.is_none()
                    && notifications.is_empty()
                    && status_bar.is_empty()
                    && terminal.is_empty()
                    && !reset_terminal_defaults
                    && speak_tab_mode.is_none()
                    && control_tile_hidden.is_none()
                    && local_buddy_pack.is_none()
                {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "specify at least one setting field to update".into(),
                    });
                }

                Ok(Self::UpdateSettings {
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
                    debug_mode,
                    notifications,
                    status_bar,
                    terminal: Box::new(terminal),
                    reset_terminal_defaults,
                    speak_tab_mode,
                    control_tile_hidden,
                    local_buddy_pack,
                })
            }
            "add_remote_host" => {
                reject_unknown_keys(
                    name,
                    args,
                    &[
                        "host_id",
                        "ssh_alias",
                        "label",
                        "tmux_session",
                        "default_working_directory",
                    ],
                )?;
                let config = build_rpc_remote_host_config(
                    &require_non_empty_string(name, args, "host_id")?,
                    &require_non_empty_string(name, args, "ssh_alias")?,
                    optional_non_empty_string(name, args, "label")?.as_deref(),
                    optional_non_empty_string(name, args, "tmux_session")?.as_deref(),
                    optional_non_empty_string(name, args, "default_working_directory")?.as_deref(),
                )
                .map_err(|message| ControlError::InvalidParams {
                    tool: name.into(),
                    message,
                })?;
                Ok(Self::AddRemoteHost { config })
            }
            "remove_remote_host" => {
                reject_unknown_keys(name, args, &["host_id", "confirm"])?;
                let raw_id = require_non_empty_string(name, args, "host_id")?;
                require_confirm(name, args, "removing a remote Host detaches its Sessions")?;
                validate_host_id(&raw_id).map_err(|err| ControlError::InvalidParams {
                    tool: name.into(),
                    message: err.to_string(),
                })?;
                Ok(Self::RemoveRemoteHost {
                    host_id: HostId::new(raw_id),
                })
            }
            "manage_addon" => {
                reject_unknown_keys(name, args, &["addon", "action", "confirm"])?;
                let invalid = |message: String| ControlError::InvalidParams {
                    tool: name.into(),
                    message,
                };
                let addon = OwOAddonId::parse(&require_non_empty_string(name, args, "addon")?)
                    .map_err(|err| invalid(err.to_string()))?;
                let action =
                    AddonLifecycleAction::parse(&require_non_empty_string(name, args, "action")?)
                        .map_err(|err| invalid(err.to_string()))?;
                if action == AddonLifecycleAction::Uninstall {
                    require_confirm(name, args, "uninstalling an add-on removes it")?;
                } else {
                    optional_bool(name, args, "confirm")?;
                }
                Ok(Self::ManageAddon { addon, action })
            }
            "list_terminal_themes" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ListTerminalThemes)
            }
            "import_ghostty_config" => {
                reject_unknown_keys(name, args, &["path", "content", "dry_run"])?;
                let path = optional_non_empty_string(name, args, "path")?;
                if let Some(ref raw_path) = path
                    && raw_path.contains('\0')
                {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "`path` cannot contain NUL bytes".into(),
                    });
                }
                let content = match args.get("content") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::String(raw)) => {
                        if raw.len() > MAX_GHOSTTY_CONFIG_BYTES {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message: format!(
                                    "`content` exceeds maximum size of {MAX_GHOSTTY_CONFIG_BYTES} bytes"
                                ),
                            });
                        }
                        Some(raw.clone())
                    }
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "`content` must be a string or null".into(),
                        });
                    }
                };
                if path.is_some() && content.is_some() {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "cannot specify both `path` and `content`".into(),
                    });
                }
                let dry_run = optional_bool(name, args, "dry_run")?.unwrap_or(false);
                Ok(Self::ImportGhosttyConfig {
                    path,
                    content,
                    dry_run,
                })
            }
            "send_toast" => {
                reject_unknown_keys(
                    name,
                    args,
                    &[
                        "kind",
                        "title",
                        "body",
                        "session_id",
                        "action",
                        "action_label",
                    ],
                )?;
                let kind = optional_non_empty_string(name, args, "kind")?
                    .map(|raw| ToastKind::parse(name, &raw))
                    .transpose()?
                    .unwrap_or(ToastKind::Info);
                let title = require_non_empty_string(name, args, "title")?;
                if title.chars().count() > MAX_TOAST_TITLE_CHARS {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: format!(
                            "`title` exceeds maximum length of {MAX_TOAST_TITLE_CHARS} characters"
                        ),
                    });
                }
                let body = optional_non_empty_string(name, args, "body")?;
                if let Some(text) = &body
                    && text.chars().count() > MAX_TOAST_BODY_CHARS
                {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: format!(
                            "`body` exceeds maximum length of {MAX_TOAST_BODY_CHARS} characters"
                        ),
                    });
                }
                let session_id = optional_session_id(name, args)?;
                let action = optional_non_empty_string(name, args, "action")?
                    .map(|raw| parse_toast_action_arg(name, &raw))
                    .transpose()?;
                let action_label = optional_non_empty_string(name, args, "action_label")?;
                if let Some(label) = &action_label {
                    if action.is_none() {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "`action_label` requires `action` to be specified".into(),
                        });
                    }
                    if label.chars().count() > MAX_TOAST_ACTION_LABEL_CHARS {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: format!(
                                "`action_label` exceeds maximum length of {MAX_TOAST_ACTION_LABEL_CHARS} characters"
                            ),
                        });
                    }
                }
                Ok(Self::SendToast {
                    kind,
                    title,
                    body,
                    session_id,
                    action,
                    action_label,
                })
            }
            "dismiss_toasts" => {
                reject_unknown_keys(name, args, &["toast_id"])?;
                let toast_id = match args.get("toast_id") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::Integer(num)) if *num > 0 => Some(ToastId::new(*num as u64)),
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "`toast_id` must be a positive integer or null".into(),
                        });
                    }
                };
                Ok(Self::DismissToasts { toast_id })
            }
            "navigate_ui" => {
                reject_unknown_keys(
                    name,
                    args,
                    &[
                        "target",
                        "action",
                        "ticket_id",
                        "query",
                        "session_id",
                        "tab",
                    ],
                )?;
                let raw_target = require_non_empty_string(name, args, "target")?;
                let raw_action = require_non_empty_string(name, args, "action")?;
                let normalized_target = raw_target.to_ascii_lowercase().replace('-', "_");
                let normalized_action = raw_action.to_ascii_lowercase();
                let has_ticket_id =
                    matches!(args.get("ticket_id"), Some(v) if !matches!(v, JsonValue::Null));
                let has_query =
                    matches!(args.get("query"), Some(v) if !matches!(v, JsonValue::Null));
                let has_session_id =
                    matches!(args.get("session_id"), Some(v) if !matches!(v, JsonValue::Null));
                let has_tab = matches!(args.get("tab"), Some(v) if !matches!(v, JsonValue::Null));

                let parse_open_close = |action: &str| -> Result<bool, ControlError> {
                    match action {
                        "open" => Ok(true),
                        "close" => Ok(false),
                        _ => Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: format!(
                                "invalid action `{raw_action}` for `{normalized_target}` (expected `open` or `close`)"
                            ),
                        }),
                    }
                };

                let target = match normalized_target.as_str() {
                    "settings" => {
                        if has_ticket_id || has_query || has_session_id {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message: "`settings` does not accept `ticket_id`, `query`, or `session_id`".into(),
                            });
                        }
                        let open = parse_open_close(&normalized_action)?;
                        let tab = if open {
                            optional_non_empty_string(name, args, "tab")?
                                .map(|raw| {
                                    SettingsTab::parse(&raw).map_err(|err| {
                                        ControlError::InvalidParams {
                                            tool: name.into(),
                                            message: err.to_string(),
                                        }
                                    })
                                })
                                .transpose()?
                        } else {
                            if has_tab {
                                return Err(ControlError::InvalidParams {
                                    tool: name.into(),
                                    message: "`tab` is only valid when opening `settings`".into(),
                                });
                            }
                            None
                        };
                        UiNavigationTarget::Settings { open, tab }
                    }
                    "kanban" => {
                        if has_ticket_id || has_query || has_session_id || has_tab {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message:
                                    "`kanban` does not accept `ticket_id`, `query`, `session_id`, or `tab`"
                                        .into(),
                            });
                        }
                        UiNavigationTarget::Kanban {
                            open: parse_open_close(&normalized_action)?,
                        }
                    }
                    "ticket_detail" => {
                        if has_query || has_session_id || has_tab {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message:
                                    "`ticket_detail` does not accept `query`, `session_id`, or `tab`"
                                        .into(),
                            });
                        }
                        let open = parse_open_close(&normalized_action)?;
                        let ticket_id = if open {
                            Some(TicketId::new(require_non_empty_string(
                                name,
                                args,
                                "ticket_id",
                            )?))
                        } else {
                            if has_ticket_id {
                                return Err(ControlError::InvalidParams {
                                    tool: name.into(),
                                    message:
                                        "`ticket_id` is only valid when opening `ticket_detail`"
                                            .into(),
                                });
                            }
                            None
                        };
                        UiNavigationTarget::TicketDetail { open, ticket_id }
                    }
                    "command_palette" => {
                        if has_ticket_id || has_session_id || has_tab {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message:
                                    "`command_palette` does not accept `ticket_id`, `session_id`, or `tab`"
                                        .into(),
                            });
                        }
                        let open = parse_open_close(&normalized_action)?;
                        let query = if open {
                            match args.get("query") {
                                None | Some(JsonValue::Null) => None,
                                Some(JsonValue::String(text)) => Some(text.clone()),
                                Some(_) => {
                                    return Err(ControlError::InvalidParams {
                                        tool: name.into(),
                                        message: "field `query` must be a string".into(),
                                    });
                                }
                            }
                        } else {
                            if has_query {
                                return Err(ControlError::InvalidParams {
                                    tool: name.into(),
                                    message: "`query` is only valid when opening `command_palette`"
                                        .into(),
                                });
                            }
                            None
                        };
                        UiNavigationTarget::CommandPalette { open, query }
                    }
                    "icon_picker" => {
                        if has_ticket_id || has_query || has_tab {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message:
                                    "`icon_picker` does not accept `ticket_id`, `query`, or `tab`"
                                        .into(),
                            });
                        }
                        let open = parse_open_close(&normalized_action)?;
                        let session_id = if open {
                            optional_session_id(name, args)?
                        } else {
                            if has_session_id {
                                return Err(ControlError::InvalidParams {
                                    tool: name.into(),
                                    message:
                                        "`session_id` is only valid when opening `icon_picker`"
                                            .into(),
                                });
                            }
                            None
                        };
                        UiNavigationTarget::IconPicker { open, session_id }
                    }
                    "ambient_picker" => {
                        if has_ticket_id || has_query || has_session_id || has_tab {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message: "`ambient_picker` does not accept `ticket_id`, `query`, `session_id`, or `tab`".into(),
                            });
                        }
                        UiNavigationTarget::AmbientPicker {
                            open: parse_open_close(&normalized_action)?,
                        }
                    }
                    "system_monitor" => {
                        if has_ticket_id || has_query || has_session_id || has_tab {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message: "`system_monitor` does not accept `ticket_id`, `query`, `session_id`, or `tab`".into(),
                            });
                        }
                        UiNavigationTarget::SystemMonitor {
                            open: parse_open_close(&normalized_action)?,
                        }
                    }
                    "session_tracker" => {
                        if has_ticket_id || has_query || has_session_id || has_tab {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message: "`session_tracker` does not accept `ticket_id`, `query`, `session_id`, or `tab`".into(),
                            });
                        }
                        UiNavigationTarget::SessionTracker {
                            open: parse_open_close(&normalized_action)?,
                        }
                    }
                    "runbook_popover" => {
                        if has_query || has_session_id || has_tab {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message: "`runbook_popover` does not accept `query`, `session_id`, or `tab`"
                                    .into(),
                            });
                        }
                        let open = parse_open_close(&normalized_action)?;
                        let ticket_id = if open {
                            Some(TicketId::new(require_non_empty_string(
                                name,
                                args,
                                "ticket_id",
                            )?))
                        } else {
                            if has_ticket_id {
                                return Err(ControlError::InvalidParams {
                                    tool: name.into(),
                                    message:
                                        "`ticket_id` is only valid when opening `runbook_popover`"
                                            .into(),
                                });
                            }
                            None
                        };
                        UiNavigationTarget::RunbookPopover { open, ticket_id }
                    }
                    "debug_hud" => {
                        if has_ticket_id || has_query || has_session_id || has_tab {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message: "`debug_hud` does not accept `ticket_id`, `query`, `session_id`, or `tab`".into(),
                            });
                        }
                        UiNavigationTarget::DebugHud {
                            open: parse_open_close(&normalized_action)?,
                        }
                    }
                    "sidebar_mode" => {
                        if has_ticket_id || has_query || has_session_id || has_tab {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message: "`sidebar_mode` does not accept `ticket_id`, `query`, `session_id`, or `tab`".into(),
                            });
                        }
                        UiNavigationTarget::SidebarMode(parse_sidebar_mode_arg(
                            name,
                            &normalized_action,
                        )?)
                    }
                    "right_tab" => {
                        if has_ticket_id || has_query || has_session_id || has_tab {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message: "`right_tab` does not accept `ticket_id`, `query`, `session_id`, or `tab`".into(),
                            });
                        }
                        UiNavigationTarget::RightTab(parse_right_drawer_tab_arg(
                            name,
                            &normalized_action,
                        )?)
                    }
                    "borderless_fullscreen" => {
                        if has_ticket_id || has_query || has_session_id || has_tab {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message: "`borderless_fullscreen` does not accept `ticket_id`, `query`, `session_id`, or `tab`".into(),
                            });
                        }
                        let enabled = match normalized_action.as_str() {
                            "on" | "enter" | "open" => Some(true),
                            "off" | "exit" | "close" => Some(false),
                            "toggle" => None,
                            _ => {
                                return Err(ControlError::InvalidParams {
                                    tool: name.into(),
                                    message: format!(
                                        "unknown borderless_fullscreen action `{raw_action}` (expected on, off, or toggle)"
                                    ),
                                });
                            }
                        };
                        UiNavigationTarget::BorderlessFullScreen { enabled }
                    }
                    _ => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: format!(
                                "unknown UI navigation target `{raw_target}` (expected settings, kanban, ticket_detail, command_palette, icon_picker, ambient_picker, system_monitor, session_tracker, runbook_popover, debug_hud, sidebar_mode, right_tab, or borderless_fullscreen)"
                            ),
                        });
                    }
                };
                Ok(Self::NavigateUi { target })
            }
            "toggle_debug_hud" => {
                reject_unknown_keys(name, args, &["open"])?;
                let open = optional_bool(name, args, "open")?;
                Ok(Self::ToggleDebugHud { open })
            }
            "run_debug_benchmark" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::RunDebugBenchmark)
            }
            "capture_screenshot" => {
                reject_unknown_keys(name, args, &["window", "open", "output"])?;
                let window = optional_non_empty_string(name, args, "window")?
                    .map(|raw| ScreenshotWindow::parse(name, &raw))
                    .transpose()?
                    .unwrap_or(ScreenshotWindow::Main);
                let open = optional_bool(name, args, "open")?.unwrap_or(false);
                let output = optional_non_empty_string(name, args, "output")?;
                Ok(Self::CaptureScreenshot {
                    window,
                    open,
                    output,
                })
            }
            "list_panels" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ListPanels)
            }
            "toggle_panel" => {
                reject_unknown_keys(name, args, &["slot"])?;
                let raw_slot = require_non_empty_string(name, args, "slot")?;
                let slot = parse_panel_slot(name, &raw_slot)?;
                Ok(Self::TogglePanel { slot })
            }
            "reset_layout" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ResetLayout)
            }
            "open_artifact" => {
                reject_unknown_keys(name, args, &["target", "title"])?;
                let target = require_non_empty_string(name, args, "target")?;
                let title = optional_non_empty_string(name, args, "title")?;
                Ok(Self::OpenArtifact { target, title })
            }
            "close_artifact" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::CloseArtifact)
            }
            "open_ui_surface" => {
                reject_unknown_keys(name, args, &["surface", "path"])?;
                let raw_surface = require_non_empty_string(name, args, "surface")?;
                let surface = OwOUiSurface::parse(&raw_surface).ok_or_else(|| {
                    ControlError::InvalidParams {
                        tool: name.into(),
                        message: format!(
                            "unknown surface `{raw_surface}` (expected config, mux, speak, hardware, macros, maker, harness, install, approve, or print)"
                        ),
                    }
                })?;
                let path = optional_non_empty_string(name, args, "path")?;
                let target = OwOUiWebViewTarget::new(surface, path.as_deref()).map_err(|err| {
                    ControlError::InvalidParams {
                        tool: name.into(),
                        message: err.to_string(),
                    }
                })?;
                Ok(Self::OpenUiSurface { target })
            }
            "open_suite" => {
                reject_unknown_keys(name, args, &["suite", "workspace", "folder_name"])?;
                let raw_suite = require_non_empty_string(name, args, "suite")?;
                let suite = raw_suite.trim().to_ascii_lowercase();
                if !crate::suites::is_valid_suite_slug(&suite) {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: format!(
                            "invalid suite slug `{raw_suite}` (expected lowercase [a-z0-9][a-z0-9_-]{{0,31}})"
                        ),
                    });
                }
                let workspace = match optional_non_empty_string(name, args, "workspace")? {
                    Some(raw_ws) => Some(
                        crate::suites::validate_suite_workspace(&raw_ws).map_err(|message| {
                            ControlError::InvalidParams {
                                tool: name.into(),
                                message,
                            }
                        })?,
                    ),
                    None => None,
                };
                let folder_name = match optional_non_empty_string(name, args, "folder_name")? {
                    Some(raw_folder) => Some(
                        crate::suites::validate_suite_name(&raw_folder, "folder_name").map_err(
                            |message| ControlError::InvalidParams {
                                tool: name.into(),
                                message,
                            },
                        )?,
                    ),
                    None => None,
                };
                Ok(Self::OpenSuite {
                    suite,
                    workspace,
                    folder_name,
                })
            }
            "close_ui_surface" => {
                reject_unknown_keys(name, args, &["surface", "all"])?;
                let surface = optional_non_empty_string(name, args, "surface")?;
                let all = optional_bool(name, args, "all")?;
                match (surface, all) {
                    (Some(surface), None | Some(false)) => {
                        if !is_valid_ui_surface_id(&surface) {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message: format!("invalid surface id `{surface}`"),
                            });
                        }
                        Ok(Self::CloseUiSurface {
                            surface: Some(surface),
                            all: false,
                        })
                    }
                    (None, Some(true)) => Ok(Self::CloseUiSurface {
                        surface: None,
                        all: true,
                    }),
                    (Some(_), Some(true)) => Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "cannot specify both `surface` and `all: true`".into(),
                    }),
                    (None, None | Some(false)) => Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "must specify either `surface` or `all: true`".into(),
                    }),
                }
            }
            "close_center_view" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::CloseCenterView)
            }
            "register_wasm_panel" => {
                reject_unknown_keys(name, args, &["id", "path", "title", "open"])?;
                let id = require_non_empty_string(name, args, "id")?;
                validate_wasm_panel_id(&id)?;
                let path = require_non_empty_string(name, args, "path")?;
                let title = optional_non_empty_string(name, args, "title")?;
                let open = optional_bool(name, args, "open")?.unwrap_or(true);
                Ok(Self::RegisterWasmPanel {
                    id,
                    path,
                    title,
                    open,
                })
            }
            "reload_panel" => {
                reject_unknown_keys(name, args, &["panel_id"])?;
                let panel_id = optional_non_empty_string(name, args, "panel_id")?;
                Ok(Self::ReloadPanel { panel_id })
            }
            "set_layout" => {
                reject_unknown_keys(
                    name,
                    args,
                    &["preset", "sidebar", "buddies_sliver", "tickets", "artifact"],
                )?;
                let preset = optional_non_empty_string(name, args, "preset")?
                    .map(|raw| LayoutPreset::parse(&raw))
                    .transpose()?;
                let sidebar = optional_bool(name, args, "sidebar")?;
                let buddies_sliver = optional_bool(name, args, "buddies_sliver")?;
                let tickets = optional_bool(name, args, "tickets")?;
                let artifact = optional_bool(name, args, "artifact")?;
                if preset.is_none()
                    && sidebar.is_none()
                    && buddies_sliver.is_none()
                    && tickets.is_none()
                    && artifact.is_none()
                {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "specify at least one of preset, sidebar, buddies_sliver, tickets, or artifact".into(),
                    });
                }
                Ok(Self::SetLayout {
                    preset,
                    sidebar,
                    buddies_sliver,
                    tickets,
                    artifact,
                })
            }
            "set_theme" => {
                reject_unknown_keys(name, args, &["preset", "overrides"])?;
                let (preset, custom_palette_id) =
                    match optional_non_empty_string(name, args, "preset")? {
                        None => (None, None),
                        Some(raw) => parse_theme_or_custom_palette_arg(name, &raw)?,
                    };
                let overrides = match args.get("overrides") {
                    None | Some(JsonValue::Null) => ThemeOverrides::default(),
                    Some(JsonValue::Object(map)) => ThemeOverrides::from_json_object(map)?,
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "overrides must be a JSON object mapping token names to #RRGGBB hex strings".into(),
                        });
                    }
                };
                if preset.is_none() && custom_palette_id.is_none() && overrides.is_empty() {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "specify at least one of preset or overrides".into(),
                    });
                }
                Ok(Self::SetTheme {
                    preset,
                    custom_palette_id,
                    overrides,
                })
            }
            "create_palette" => {
                reject_unknown_keys(
                    name,
                    args,
                    &["id", "label", "base_preset", "colors", "activate"],
                )?;
                let activate = optional_bool(name, args, "activate")?.unwrap_or(false);
                let palette = CustomPaletteAsset::from_create_json(arguments)?;
                Ok(Self::CreatePalette { palette, activate })
            }
            "list_palettes" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ListPalettes)
            }
            "delete_palette" => {
                reject_unknown_keys(name, args, &["id"])?;
                let raw_id = require_non_empty_string(name, args, "id")?;
                let id = validate_custom_palette_id(&raw_id)?;
                Ok(Self::DeletePalette { id })
            }
            "create_ambient" => {
                reject_unknown_keys(
                    name,
                    args,
                    &[
                        "id",
                        "label",
                        "speed",
                        "gradient",
                        "layers",
                        "particles",
                        "events",
                        "activate",
                    ],
                )?;
                let activate = optional_bool(name, args, "activate")?.unwrap_or(false);
                let spec = CustomAmbientSpec::from_create_json(arguments)?;
                Ok(Self::CreateAmbient { spec, activate })
            }
            "list_ambients" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ListAmbients)
            }
            "delete_ambient" => {
                reject_unknown_keys(name, args, &["id"])?;
                let raw_id = require_non_empty_string(name, args, "id")?;
                let id = validate_custom_ambient_id(&raw_id)?;
                Ok(Self::DeleteAmbient { id })
            }
            "create_buddy_sprite" => {
                reject_unknown_keys(
                    name,
                    args,
                    &[
                        "id",
                        "label",
                        "description",
                        "frames",
                        "session_id",
                        "apply_to_all",
                    ],
                )?;
                let raw_id = require_non_empty_string(name, args, "id")?;
                let id = validate_asset_id(&raw_id)?;
                let label = optional_non_empty_string(name, args, "label")?;
                let description = optional_non_empty_string(name, args, "description")?;
                let raw_frames = args
                    .get("frames")
                    .ok_or_else(|| ControlError::InvalidParams {
                        tool: name.into(),
                        message: "missing required object `frames`".into(),
                    })?;
                let states = CustomBuddyAsset::parse_frame_inputs_json(raw_frames)?;
                for inputs in states.values() {
                    for input in inputs {
                        let _ = input.clone().into_validated_data()?;
                    }
                }
                let session_id = optional_session_id(name, args)?;
                let apply_to_all = optional_bool(name, args, "apply_to_all")?.unwrap_or(false);
                Ok(Self::CreateBuddySprite {
                    id,
                    label,
                    description,
                    states,
                    session_id,
                    apply_to_all,
                })
            }
            "list_buddy_sprites" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ListBuddySprites)
            }
            "delete_buddy_sprite" => {
                reject_unknown_keys(name, args, &["id"])?;
                let raw_id = require_non_empty_string(name, args, "id")?;
                let id = validate_asset_id(&raw_id)?;
                Ok(Self::DeleteBuddySprite { id })
            }
            "get_keep_alive_status" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::GetKeepAliveStatus)
            }
            "toggle_keep_alive" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ToggleKeepAlive)
            }
            "request_lid_sleep_approval" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::RequestLidSleepApproval)
            }
            "set_buddy_species" => {
                reject_unknown_keys(name, args, &["session_id", "species"])?;
                let session_id = require_session_id(name, args)?;
                let raw_species = require_non_empty_string(name, args, "species")?;
                let sprite = if let Some(custom_id) = raw_species.strip_prefix("custom:") {
                    let id = validate_buddy_selection_id(custom_id)?;
                    BuddySpriteCommand::CustomBuddy { id }
                } else if raw_species.starts_with(LOCAL_PACK_BUDDY_PREFIX) {
                    let id = validate_buddy_selection_id(&raw_species)?;
                    BuddySpriteCommand::CustomBuddy { id }
                } else if raw_species.contains(':') {
                    BuddySpriteCommand::Icon(BuddyIconId::parse_wire_id(&raw_species).map_err(
                        |err| ControlError::InvalidParams {
                            tool: name.into(),
                            message: err.to_string(),
                        },
                    )?)
                } else {
                    let species = parse_species_name(&raw_species).map_err(|err| {
                        ControlError::InvalidParams {
                            tool: name.into(),
                            message: err.to_string(),
                        }
                    })?;
                    BuddySpriteCommand::Species(species)
                };
                Ok(Self::SetBuddySprite { session_id, sprite })
            }
            "set_buddy_sprite" => {
                reject_unknown_keys(
                    name,
                    args,
                    &[
                        "session_id",
                        "species",
                        "icon",
                        "custom_buddy_id",
                        "custom_rgba",
                        "clear",
                    ],
                )?;
                let session_id = require_session_id(name, args)?;
                let has_species =
                    matches!(args.get("species"), Some(v) if !matches!(v, JsonValue::Null));
                let has_icon = matches!(args.get("icon"), Some(v) if !matches!(v, JsonValue::Null));
                let has_custom_buddy =
                    matches!(args.get("custom_buddy_id"), Some(v) if !matches!(v, JsonValue::Null));
                let has_custom =
                    matches!(args.get("custom_rgba"), Some(v) if !matches!(v, JsonValue::Null));
                let clear = optional_bool(name, args, "clear")?.unwrap_or(false);
                let chosen = usize::from(has_species)
                    + usize::from(has_icon)
                    + usize::from(has_custom_buddy)
                    + usize::from(has_custom)
                    + usize::from(clear);
                if chosen != 1 {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message:
                            "specify exactly one of `species`, `icon`, `custom_buddy_id`, `custom_rgba`, or `clear: true`"
                                .into(),
                    });
                }
                let sprite = if clear {
                    BuddySpriteCommand::Clear
                } else if has_species {
                    BuddySpriteCommand::Species(require_buddy_species(name, args)?)
                } else if has_custom_buddy {
                    let raw_id = require_non_empty_string(name, args, "custom_buddy_id")?;
                    let stripped = raw_id.strip_prefix("custom:").unwrap_or(&raw_id);
                    let id = validate_buddy_selection_id(stripped)?;
                    BuddySpriteCommand::CustomBuddy { id }
                } else if has_icon {
                    let raw_icon = require_non_empty_string(name, args, "icon")?;
                    if let Some(custom_id) = raw_icon.strip_prefix("custom:") {
                        let id = validate_buddy_selection_id(custom_id)?;
                        BuddySpriteCommand::CustomBuddy { id }
                    } else if raw_icon.starts_with(LOCAL_PACK_BUDDY_PREFIX) {
                        let id = validate_buddy_selection_id(&raw_icon)?;
                        BuddySpriteCommand::CustomBuddy { id }
                    } else {
                        BuddySpriteCommand::Icon(BuddyIconId::parse_wire_id(&raw_icon).map_err(
                            |err| ControlError::InvalidParams {
                                tool: name.into(),
                                message: err.to_string(),
                            },
                        )?)
                    }
                } else {
                    let Some(custom_map) = args.get("custom_rgba").and_then(JsonValue::as_object)
                    else {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message:
                                "custom_rgba must be an object with width, height, and rgba_base64"
                                    .into(),
                        });
                    };
                    reject_unknown_keys(name, custom_map, &["width", "height", "rgba_base64"])?;
                    let width = require_u32(name, custom_map, "width")?;
                    let height = require_u32(name, custom_map, "height")?;
                    let rgba_base64 = require_non_empty_string(name, custom_map, "rgba_base64")?;
                    let rgba = decode_base64(&rgba_base64)?;
                    let grid = CustomSpriteGrid::new(width, height, rgba).map_err(|err| {
                        ControlError::InvalidParams {
                            tool: name.into(),
                            message: err.to_string(),
                        }
                    })?;
                    BuddySpriteCommand::CustomRgba {
                        width: grid.width(),
                        height: grid.height(),
                        rgba_base64,
                        rgba: grid.rgba().to_vec(),
                    }
                };
                Ok(Self::SetBuddySprite { session_id, sprite })
            }
            "set_buddy_note" => {
                reject_unknown_keys(name, args, &["session_id", "note"])?;
                let session_id = require_session_id(name, args)?;
                let note = match args.get("note") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::String(text)) => {
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message:
                                    "`note` cannot be empty or whitespace-only (pass null to clear)"
                                        .into(),
                            });
                        }
                        let char_count = trimmed.chars().count();
                        if char_count > MAX_CUSTOM_NOTE_CHARS {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message: format!(
                                    "`note` length {char_count} exceeds maximum {MAX_CUSTOM_NOTE_CHARS} characters"
                                ),
                            });
                        }
                        Some(trimmed.to_string())
                    }
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "`note` must be a string or null".into(),
                        });
                    }
                };
                Ok(Self::SetBuddyNote { session_id, note })
            }
            "rename_session" => {
                reject_unknown_keys(name, args, &["session_id", "title"])?;
                let session_id = require_session_id(name, args)?;
                let raw_title = match args.get("title") {
                    Some(JsonValue::String(text)) => text,
                    _ => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "`title` must be a non-empty string".into(),
                        });
                    }
                };
                if raw_title.chars().any(char::is_control) {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "`title` cannot contain control characters".into(),
                    });
                }
                let trimmed = raw_title.trim();
                if trimmed.is_empty() {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "`title` cannot be empty or whitespace-only".into(),
                    });
                }
                Ok(Self::RenameSession {
                    session_id,
                    title: trimmed.to_string(),
                })
            }
            "list_sessions" => {
                reject_unknown_keys(name, args, &["host_id", "status"])?;
                let host_id = optional_non_empty_string(name, args, "host_id")?.map(HostId::new);
                let status = optional_non_empty_string(name, args, "status")?
                    .map(|raw| parse_session_status(&raw))
                    .transpose()?;
                Ok(Self::ListSessions { host_id, status })
            }
            "get_session_status" => {
                reject_unknown_keys(name, args, &["session_id"])?;
                let session_id = require_session_id(name, args)?;
                Ok(Self::GetSessionStatus { session_id })
            }
            "register_external_app_session" => {
                reject_unknown_keys(
                    name,
                    args,
                    &[
                        "title",
                        "bundle_id",
                        "app_name",
                        "pid",
                        "surface",
                        "window_key",
                        "folder",
                        "adopt_session_id",
                    ],
                )?;
                let title = require_non_empty_string(name, args, "title")?;
                if title.chars().any(char::is_control) {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "field `title` cannot contain control characters".into(),
                    });
                }
                let bundle_id = optional_non_empty_string(name, args, "bundle_id")?;
                let app_name = optional_non_empty_string(name, args, "app_name")?;
                let pid = match args.get("pid") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::Integer(value)) if *value > 0 => {
                        let parsed =
                            u32::try_from(*value).map_err(|_| ControlError::InvalidParams {
                                tool: name.into(),
                                message: "field `pid` exceeds u32 range".into(),
                            })?;
                        Some(parsed)
                    }
                    _ => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "field `pid` must be a positive integer".into(),
                        });
                    }
                };
                let surface = match optional_non_empty_string(name, args, "surface")? {
                    Some(raw) => Some(ExternalAppTarget::parse_surface(&raw).map_err(|err| {
                        ControlError::InvalidParams {
                            tool: name.into(),
                            message: err.to_string(),
                        }
                    })?),
                    None => None,
                };
                let window_key = optional_non_empty_string(name, args, "window_key")?;
                let folder = optional_non_empty_string(name, args, "folder")?;
                let adopt_session_id = match args.get("adopt_session_id") {
                    None | Some(JsonValue::Null) => None,
                    Some(value) => Some(parse_session_id_json_value(name, value)?),
                };
                let target =
                    ExternalAppTarget::new_with_surface(bundle_id, app_name, pid, surface, None)
                        .and_then(|target| target.with_window_key(window_key))
                        .map_err(|err| ControlError::InvalidParams {
                            tool: name.into(),
                            message: err.to_string(),
                        })?;
                Ok(Self::RegisterExternalAppSession {
                    title,
                    bundle_id: target.bundle_id,
                    app_name: target.app_name,
                    pid: target.pid,
                    surface: target.surface,
                    window_key: target.window_key,
                    folder,
                    adopt_session_id,
                })
            }
            "release_external_app_session" => {
                reject_unknown_keys(name, args, &["session_id"])?;
                let session_id = require_session_id(name, args)?;
                Ok(Self::ReleaseExternalAppSession { session_id })
            }
            "set_session_status" => {
                reject_unknown_keys(
                    name,
                    args,
                    &["session_id", "status", "subtitle", "indicator"],
                )?;
                let session_id = require_session_id(name, args)?;
                let raw_status = require_non_empty_string(name, args, "status")?;
                let status = parse_session_status(&raw_status).map_err(|err| {
                    ControlError::InvalidParams {
                        tool: name.into(),
                        message: err.to_string(),
                    }
                })?;
                let subtitle = match args.get("subtitle") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::String(raw)) => {
                        let validated = validate_external_app_subtitle(raw).map_err(|err| {
                            ControlError::InvalidParams {
                                tool: name.into(),
                                message: err.to_string(),
                            }
                        })?;
                        Some(validated.unwrap_or_default())
                    }
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "field `subtitle` must be a string".into(),
                        });
                    }
                };
                let indicator = match args.get("indicator") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::String(raw)) => Some(parse_session_indicator(raw)?),
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "field `indicator` must be a string".into(),
                        });
                    }
                };
                Ok(Self::SetSessionStatus {
                    session_id,
                    status,
                    subtitle,
                    indicator,
                })
            }
            "get_session_stage_rect" => {
                reject_unknown_keys(name, args, &["session_id"])?;
                let session_id = require_session_id(name, args)?;
                Ok(Self::GetSessionStageRect { session_id })
            }
            "list_configured_apps" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ListConfiguredApps)
            }
            "launch_configured_app" => {
                reject_unknown_keys(name, args, &["app_id"])?;
                let raw_id = require_non_empty_string(name, args, "app_id")?;
                let app_id =
                    validate_mux_app_id(&raw_id).map_err(|err| ControlError::InvalidParams {
                        tool: name.into(),
                        message: err.to_string(),
                    })?;
                Ok(Self::LaunchConfiguredApp { app_id })
            }
            "list_presets" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ListPresets)
            }
            "launch_preset" => {
                reject_unknown_keys(name, args, &["slug"])?;
                let raw_slug = require_non_empty_string(name, args, "slug")?;
                let slug = validate_workspace_preset_slug(&raw_slug).map_err(|err| {
                    ControlError::InvalidParams {
                        tool: name.into(),
                        message: err.to_string(),
                    }
                })?;
                Ok(Self::LaunchPreset { slug })
            }
            "save_preset" => {
                reject_unknown_keys(name, args, &["slug", "label"])?;
                let raw_slug = require_non_empty_string(name, args, "slug")?;
                let slug = validate_workspace_preset_slug(&raw_slug).map_err(|err| {
                    ControlError::InvalidParams {
                        tool: name.into(),
                        message: err.to_string(),
                    }
                })?;
                let label = optional_non_empty_string(name, args, "label")?;
                Ok(Self::SavePreset { slug, label })
            }
            "focus_session" => {
                reject_unknown_keys(name, args, &["session_id", "index", "activate"])?;
                let has_session_id =
                    matches!(args.get("session_id"), Some(v) if !matches!(v, JsonValue::Null));
                let has_index =
                    matches!(args.get("index"), Some(v) if !matches!(v, JsonValue::Null));
                if has_session_id == has_index {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "specify exactly one of `session_id` or `index`".into(),
                    });
                }
                let target = if has_session_id {
                    FocusTarget::SessionId(require_session_id(name, args)?)
                } else {
                    FocusTarget::Index(require_one_based_index(name, args, "index")?)
                };
                let activate = optional_bool(name, args, "activate")?.unwrap_or(true);
                Ok(Self::FocusSession { target, activate })
            }
            "cycle_session" => {
                reject_unknown_keys(name, args, &["direction", "activate"])?;
                let raw_direction = require_non_empty_string(name, args, "direction")?;
                let direction = CycleDirection::parse(&raw_direction)?;
                let activate = optional_bool(name, args, "activate")?.unwrap_or(true);
                Ok(Self::CycleSession {
                    direction,
                    activate,
                })
            }
            "focus_next_attention" => {
                reject_unknown_keys(name, args, &["activate"])?;
                let activate = optional_bool(name, args, "activate")?.unwrap_or(true);
                Ok(Self::FocusNextAttention { activate })
            }
            "activate" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::Activate)
            }
            "list_tickets" => {
                reject_unknown_keys(name, args, &["state", "repository"])?;
                let state = optional_non_empty_string(name, args, "state")?
                    .map(|raw| parse_ticket_state(&raw))
                    .transpose()?;
                let repository = optional_non_empty_string(name, args, "repository")?
                    .map(|raw| {
                        RepoSlug::parse(&raw).map_err(|err| ControlError::InvalidParams {
                            tool: name.into(),
                            message: err.to_string(),
                        })
                    })
                    .transpose()?;
                Ok(Self::ListTickets { state, repository })
            }
            "set_ticket_filter" => {
                reject_unknown_keys(name, args, &["filter"])?;
                let raw_filter = require_non_empty_string(name, args, "filter")?;
                let filter = parse_ticket_filter(name, &raw_filter)?;
                Ok(Self::SetTicketFilter { filter })
            }
            "focus_ticket" => {
                reject_unknown_keys(name, args, &["ticket_id", "activate"])?;
                let ticket_id = TicketId::new(require_non_empty_string(name, args, "ticket_id")?);
                let activate = optional_bool(name, args, "activate")?.unwrap_or(true);
                Ok(Self::FocusTicket {
                    ticket_id,
                    activate,
                })
            }
            "open_ticket_launcher" => {
                reject_unknown_keys(name, args, &["ticket_id"])?;
                let ticket_id = TicketId::new(require_non_empty_string(name, args, "ticket_id")?);
                Ok(Self::OpenTicketLauncher { ticket_id })
            }
            "select_launcher_host" => {
                reject_unknown_keys(name, args, &["host_id"])?;
                let host_id = HostId::new(require_non_empty_string(name, args, "host_id")?);
                Ok(Self::SelectLauncherHost { host_id })
            }
            "select_launcher_agent" => {
                reject_unknown_keys(name, args, &["agent"])?;
                let agent = require_non_empty_string(name, args, "agent")?;
                if !is_valid_agent_command(&agent) {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: format!(
                            "invalid agent command `{agent}` (must be a single non-empty command without whitespace or control characters)"
                        ),
                    });
                }
                Ok(Self::SelectLauncherAgent { agent })
            }
            "confirm_ticket_launcher" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ConfirmTicketLauncher)
            }
            "cancel_ticket_launcher" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::CancelTicketLauncher)
            }
            "create_session" => {
                reject_unknown_keys(
                    name,
                    args,
                    &[
                        "host_id",
                        "title",
                        "working_directory",
                        "program",
                        "args",
                        "agent_profile",
                        "folder_id",
                        "activate",
                    ],
                )?;
                let host_id = optional_non_empty_string(name, args, "host_id")?.map(HostId::new);
                let title = optional_non_empty_string(name, args, "title")?;
                let working_directory = optional_non_empty_string(name, args, "working_directory")?;
                let program = optional_non_empty_string(name, args, "program")?;
                let cmd_args = optional_string_array(name, args, "args")?;
                let agent_profile = optional_non_empty_string(name, args, "agent_profile")?;
                let folder_id = optional_non_empty_string(name, args, "folder_id")?;
                let activate = optional_bool(name, args, "activate")?.unwrap_or(true);
                if agent_profile.is_some() && (program.is_some() || !cmd_args.is_empty()) {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "`agent_profile` cannot be combined with `program` or `args`"
                            .into(),
                    });
                }
                Ok(Self::CreateSession {
                    host_id,
                    title,
                    working_directory,
                    program,
                    args: cmd_args,
                    agent_profile,
                    folder_id,
                    activate,
                })
            }
            "close_session" => {
                reject_unknown_keys(name, args, &["session_id"])?;
                let session_id = optional_session_id(name, args)?;
                Ok(Self::CloseSession { session_id })
            }
            "dispatch_ticket" => {
                reject_unknown_keys(name, args, &["ticket_id", "host_id", "agent"])?;
                let ticket_id = TicketId::new(require_non_empty_string(name, args, "ticket_id")?);
                let host_id = optional_non_empty_string(name, args, "host_id")?.map(HostId::new);
                let agent = optional_non_empty_string(name, args, "agent")?;
                Ok(Self::DispatchTicket {
                    ticket_id,
                    host_id,
                    agent,
                })
            }
            "send_keys" => {
                reject_unknown_keys(
                    name,
                    args,
                    &[
                        "session_id",
                        "text",
                        "key",
                        "keys",
                        "enter",
                        "bracketed_paste",
                    ],
                )?;
                let session_id = optional_session_id(name, args)?;
                let text = match args.get("text") {
                    None | Some(JsonValue::Null) => String::new(),
                    Some(JsonValue::String(value)) => value.clone(),
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "field `text` must be a string".into(),
                        });
                    }
                };
                if text.len() > MAX_SEND_KEYS_BYTES {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: format!(
                            "`text` exceeds maximum {MAX_SEND_KEYS_BYTES} bytes ({})",
                            text.len()
                        ),
                    });
                }
                let has_single_key =
                    matches!(args.get("key"), Some(v) if !matches!(v, JsonValue::Null));
                let has_keys_array =
                    matches!(args.get("keys"), Some(v) if !matches!(v, JsonValue::Null));
                if has_single_key && has_keys_array {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "specify either `key` or `keys`, not both".into(),
                    });
                }
                let raw_keys = if has_single_key {
                    vec![require_non_empty_string(name, args, "key")?]
                } else {
                    optional_string_array(name, args, "keys")?
                };
                if raw_keys.len() > MAX_SEND_KEY_EVENTS {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: format!(
                            "`keys` exceeds maximum {MAX_SEND_KEY_EVENTS} events ({})",
                            raw_keys.len()
                        ),
                    });
                }
                let mut keys = Vec::with_capacity(raw_keys.len());
                for raw_key in raw_keys {
                    let _validated = parse_terminal_key_name(&raw_key)?;
                    keys.push(raw_key.trim().to_ascii_lowercase());
                }
                let enter = optional_bool(name, args, "enter")?.unwrap_or(false);
                if text.is_empty() && keys.is_empty() && !enter {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message:
                            "specify non-empty `text`, at least one `key`/`keys`, or `enter: true`"
                                .into(),
                    });
                }
                let bracketed_paste =
                    optional_bool(name, args, "bracketed_paste")?.unwrap_or(false);
                Ok(Self::SendKeys {
                    session_id,
                    text,
                    keys,
                    enter,
                    bracketed_paste,
                })
            }
            "read_terminal" => {
                reject_unknown_keys(
                    name,
                    args,
                    &[
                        "session_id",
                        "scrollback_lines",
                        "offset",
                        "format",
                        "copy_to_clipboard",
                    ],
                )?;
                let session_id = optional_session_id(name, args)?;
                let scrollback_lines = optional_usize_in_range(
                    name,
                    args,
                    "scrollback_lines",
                    1,
                    MAX_READ_TERMINAL_SCROLLBACK_LINES,
                )?;
                let offset =
                    optional_usize_in_range(name, args, "offset", 0, MAX_READ_TERMINAL_OFFSET)?;
                let format = match optional_non_empty_string(name, args, "format")? {
                    Some(raw) => TerminalOutputFormat::parse(name, &raw)?,
                    None => TerminalOutputFormat::Plain,
                };
                let copy_to_clipboard =
                    optional_bool(name, args, "copy_to_clipboard")?.unwrap_or(false);
                Ok(Self::ReadTerminal {
                    session_id,
                    scrollback_lines,
                    offset,
                    format,
                    copy_to_clipboard,
                })
            }
            "create_folder" => {
                reject_unknown_keys(name, args, &["name", "session_id"])?;
                let folder_name = optional_non_empty_string(name, args, "name")?;
                let session_id = optional_session_id(name, args)?;
                Ok(Self::CreateFolder {
                    name: folder_name,
                    session_id,
                })
            }
            "rename_folder" => {
                reject_unknown_keys(name, args, &["folder_id", "name"])?;
                let folder_id = require_non_empty_string(name, args, "folder_id")?;
                let folder_name = require_non_empty_string(name, args, "name")?;
                Ok(Self::RenameFolder {
                    folder_id,
                    name: folder_name,
                })
            }
            "set_folder_collapsed" => {
                reject_unknown_keys(name, args, &["folder_id", "collapsed"])?;
                let folder_id = require_non_empty_string(name, args, "folder_id")?;
                let collapsed = require_bool(name, args, "collapsed")?;
                Ok(Self::SetFolderCollapsed {
                    folder_id,
                    collapsed,
                })
            }
            "move_session_to_folder" => {
                reject_unknown_keys(name, args, &["session_id", "folder_id"])?;
                let session_id = require_session_id(name, args)?;
                let folder_id = optional_non_empty_string(name, args, "folder_id")?;
                Ok(Self::MoveSessionToFolder {
                    session_id,
                    folder_id,
                })
            }
            "ungroup_folder" => {
                reject_unknown_keys(name, args, &["folder_id"])?;
                let folder_id = require_non_empty_string(name, args, "folder_id")?;
                Ok(Self::UngroupFolder { folder_id })
            }
            "close_folder" => {
                reject_unknown_keys(name, args, &["folder_id"])?;
                let folder_id = require_non_empty_string(name, args, "folder_id")?;
                Ok(Self::CloseFolder { folder_id })
            }
            "reorder_sidebar_items" => {
                reject_unknown_keys(name, args, &["session_ids", "folder_ids"])?;
                let session_ids = optional_session_id_array(name, args, "session_ids")?;
                let folder_ids = optional_non_empty_string_array(name, args, "folder_ids")?;
                if session_ids.as_ref().is_none_or(Vec::is_empty)
                    && folder_ids.as_ref().is_none_or(Vec::is_empty)
                {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message:
                            "specify at least one non-empty `session_ids` or `folder_ids` array"
                                .into(),
                    });
                }
                Ok(Self::ReorderSidebarItems {
                    session_ids,
                    folder_ids,
                })
            }
            "list_agent_profiles" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ListAgentProfiles)
            }
            "list_unattached_tmux_panes" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ListUnattachedTmuxPanes)
            }
            "attach_tmux_pane" => {
                reject_unknown_keys(name, args, &["host_id", "tmux_pane_id"])?;
                let host_id = HostId::new(require_non_empty_string(name, args, "host_id")?);
                let tmux_pane_id = require_non_empty_string(name, args, "tmux_pane_id")?;
                Ok(Self::AttachTmuxPane {
                    host_id,
                    tmux_pane_id,
                })
            }
            "list_session_history" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ListSessionHistory)
            }
            "reopen_closed_session" => {
                reject_unknown_keys(name, args, &["index", "tmux_pane_id", "title"])?;
                let index = optional_usize_in_range(name, args, "index", 0, 10_000)?;
                let tmux_pane_id = optional_non_empty_string(name, args, "tmux_pane_id")?;
                let title = optional_non_empty_string(name, args, "title")?;
                if index.is_none() && tmux_pane_id.is_none() && title.is_none() {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message:
                            "specify at least one selector: `index`, `tmux_pane_id`, or `title`"
                                .into(),
                    });
                }
                Ok(Self::ReopenClosedSession {
                    index,
                    tmux_pane_id,
                    title,
                })
            }
            "delete_session_history_entry" => {
                reject_unknown_keys(name, args, &["index", "tmux_pane_id", "title"])?;
                let index = optional_usize_in_range(name, args, "index", 0, 10_000)?;
                let tmux_pane_id = optional_non_empty_string(name, args, "tmux_pane_id")?;
                let title = optional_non_empty_string(name, args, "title")?;
                if index.is_none() && tmux_pane_id.is_none() && title.is_none() {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message:
                            "specify at least one selector: `index`, `tmux_pane_id`, or `title`"
                                .into(),
                    });
                }
                Ok(Self::DeleteSessionHistoryEntry {
                    index,
                    tmux_pane_id,
                    title,
                })
            }
            "clear_session_history" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ClearSessionHistory)
            }
            "clear_all_sessions" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ClearAllSessions)
            }
            "delete_preset" => {
                reject_unknown_keys(name, args, &["slug"])?;
                let slug = require_non_empty_string(name, args, "slug")?;
                crate::presets::validate_workspace_preset_slug(&slug).map_err(|err| {
                    ControlError::InvalidParams {
                        tool: name.into(),
                        message: err.to_string(),
                    }
                })?;
                Ok(Self::DeletePreset { slug })
            }
            "refresh_all" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::RefreshAll)
            }
            "refresh_tickets" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::RefreshTickets)
            }
            "refresh_artifacts" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::RefreshArtifacts)
            }
            "refresh_system_monitor" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::RefreshSystemMonitor)
            }
            "clear_scrollback" => {
                reject_unknown_keys(name, args, &["role"])?;
                let role = match optional_non_empty_string(name, args, "role")? {
                    Some(raw) => TerminalRoleTarget::parse(name, &raw)?,
                    None => TerminalRoleTarget::Center,
                };
                Ok(Self::ClearScrollback { role })
            }
            "copy_terminal_screen" => {
                reject_unknown_keys(name, args, &["session_id", "role", "format"])?;
                let session_id = optional_session_id(name, args)?;
                let role = match optional_non_empty_string(name, args, "role")? {
                    Some(raw) => TerminalRoleTarget::parse(name, &raw)?,
                    None => TerminalRoleTarget::Center,
                };
                let format = match optional_non_empty_string(name, args, "format")? {
                    Some(raw) => TerminalOutputFormat::parse(name, &raw)?,
                    None => TerminalOutputFormat::Plain,
                };
                Ok(Self::CopyTerminalScreen {
                    session_id,
                    role,
                    format,
                })
            }
            "share_artifact_gist" => {
                reject_unknown_keys(name, args, &["path", "title"])?;
                let path = optional_non_empty_string(name, args, "path")?;
                let title = optional_non_empty_string(name, args, "title")?;
                Ok(Self::ShareArtifactGist { path, title })
            }
            "open_artifact_in_browser" => {
                reject_unknown_keys(name, args, &["path"])?;
                let path = optional_non_empty_string(name, args, "path")?;
                Ok(Self::OpenArtifactInBrowser { path })
            }
            "show_terminal_keep_tabs" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ShowTerminalKeepTabs)
            }
            "open_sample_artifact" => {
                reject_unknown_keys(name, args, &["kind"])?;
                let kind = match optional_non_empty_string(name, args, "kind")? {
                    Some(raw) => SampleArtifactKind::parse(name, &raw)?,
                    None => SampleArtifactKind::Wasm,
                };
                Ok(Self::OpenSampleArtifact { kind })
            }
            "ensure_helper_session" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::EnsureHelperSession)
            }
            "restart_helper_session" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::RestartHelperSession)
            }
            "launch_speak" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::LaunchSpeak)
            }
            "refresh_speak_transcripts" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::RefreshSpeakTranscripts)
            }
            "select_speak_tab" => {
                reject_unknown_keys(name, args, &["tab"])?;
                let raw_tab = require_non_empty_string(name, args, "tab")?;
                let tab = SpeakTabTarget::parse(name, &raw_tab)?;
                Ok(Self::SelectSpeakTab { tab })
            }
            "open_speak_transcript" => {
                reject_unknown_keys(name, args, &["id"])?;
                let id = require_non_empty_string(name, args, "id")?;
                Ok(Self::OpenSpeakTranscript { id })
            }
            "close_speak_transcript" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::CloseSpeakTranscript)
            }
            "insert_speak_transcript" => {
                reject_unknown_keys(name, args, &["text", "id"])?;
                let text = optional_non_empty_string(name, args, "text")?;
                let id = optional_non_empty_string(name, args, "id")?;
                Ok(Self::InsertSpeakTranscript { text, id })
            }
            "select_system_monitor_host" => {
                reject_unknown_keys(name, args, &["host_id"])?;
                let host_id = HostId::new(require_non_empty_string(name, args, "host_id")?);
                Ok(Self::SelectSystemMonitorHost { host_id })
            }
            "nudge_daily_audit" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::NudgeDailyAudit)
            }
            "list_local_buddy_packs" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ListLocalBuddyPacks)
            }
            "preview_ambient" => {
                reject_unknown_keys(name, args, &["preset", "custom_ambient_id"])?;
                let preset = optional_non_empty_string(name, args, "preset")?
                    .map(|raw| {
                        AmbientPreset::from_slug(&raw).ok_or_else(|| ControlError::InvalidParams {
                            tool: name.into(),
                            message: format!("unknown ambient preset `{raw}`"),
                        })
                    })
                    .transpose()?;
                let custom_ambient_id = optional_non_empty_string(name, args, "custom_ambient_id")?
                    .map(|raw| validate_asset_id(&raw))
                    .transpose()?;
                match (&preset, &custom_ambient_id) {
                    (Some(_), Some(_)) | (None, None) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "specify exactly one of `preset` or `custom_ambient_id`"
                                .into(),
                        });
                    }
                    _ => {}
                }
                Ok(Self::PreviewAmbient {
                    preset,
                    custom_ambient_id,
                })
            }
            "clear_ambient_preview" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ClearAmbientPreview)
            }
            "next_ambient_preset" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::NextAmbientPreset)
            }
            "cycle_panel_layout" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::CyclePanelLayout)
            }
            "toggle_drawer_section" => {
                reject_unknown_keys(name, args, &["drawer", "session_id"])?;
                let raw_drawer = require_non_empty_string(name, args, "drawer")?;
                let drawer = DrawerSectionTarget::parse(name, &raw_drawer)?;
                let session_id = require_session_id(name, args)?;
                Ok(Self::ToggleDrawerSection { drawer, session_id })
            }
            "dismiss_ticket_dispatch_notice" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::DismissTicketDispatchNotice)
            }
            "request_orchestrate" => {
                reject_unknown_keys(name, args, &["reason"])?;
                let reason = optional_non_empty_string(name, args, "reason")?;
                Ok(Self::RequestOrchestrate { reason })
            }
            "get_approval" => {
                reject_unknown_keys(name, args, &["approval_id"])?;
                let approval_id = require_non_empty_string(name, args, "approval_id")?;
                if !is_valid_approval_id(&approval_id) {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: format!("invalid `approval_id` `{approval_id}`"),
                    });
                }
                Ok(Self::GetApproval { approval_id })
            }
            "browser.navigate" | "browser_navigate" => {
                reject_unknown_keys(name, args, &["url", "title"])?;
                let raw_url = require_non_empty_string(name, args, "url")?;
                let url = Session::validate_browser_url(&raw_url).map_err(|err| {
                    ControlError::InvalidParams {
                        tool: name.into(),
                        message: err.to_string(),
                    }
                })?;
                let title = optional_non_empty_string(name, args, "title")?;
                if let Some(ref t) = title
                    && (t.chars().count() > 160 || t.chars().any(char::is_control))
                {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "`title` must be <= 160 chars without control characters".into(),
                    });
                }
                Ok(Self::BrowserNavigate { url, title })
            }
            "browser.reload" | "browser_reload" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::BrowserReload)
            }
            "browser.back" | "browser_back" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::BrowserBack)
            }
            "browser.forward" | "browser_forward" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::BrowserForward)
            }
            "browser.click" | "browser_click" => {
                reject_unknown_keys(name, args, &["selector", "x", "y"])?;
                let selector = optional_non_empty_string(name, args, "selector")?;
                if let Some(ref sel) = selector
                    && (sel.chars().count() > 1_024 || sel.chars().any(char::is_control))
                {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "`selector` must be <= 1024 chars without control characters".into(),
                    });
                }
                let x = parse_optional_browser_coord(name, args, "x")?;
                let y = parse_optional_browser_coord(name, args, "y")?;
                if selector.is_none() && (x.is_none() || y.is_none()) {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "provide either `selector` or both `x` and `y` coordinates".into(),
                    });
                }
                if x.is_some() != y.is_some() {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "`x` and `y` must be provided together".into(),
                    });
                }
                Ok(Self::BrowserClick { selector, x, y })
            }
            "browser.type" | "browser_type" => {
                reject_unknown_keys(name, args, &["text", "selector"])?;
                let text = match args.get("text") {
                    Some(JsonValue::String(s)) => {
                        if s.len() > MAX_SEND_KEYS_BYTES {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message: format!("`text` exceeds {MAX_SEND_KEYS_BYTES} bytes"),
                            });
                        }
                        s.clone()
                    }
                    _ => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "missing required string field `text`".into(),
                        });
                    }
                };
                let selector = optional_non_empty_string(name, args, "selector")?;
                if let Some(ref sel) = selector
                    && (sel.chars().count() > 1_024 || sel.chars().any(char::is_control))
                {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "`selector` must be <= 1024 chars without control characters".into(),
                    });
                }
                Ok(Self::BrowserType { text, selector })
            }
            "browser.key" | "browser_key" => {
                reject_unknown_keys(name, args, &["code", "duration_ms"])?;
                let code = require_non_empty_string(name, args, "code")?;
                if code.chars().count() > 64 || code.chars().any(char::is_control) {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "`code` must be <= 64 chars without control characters".into(),
                    });
                }
                let duration_ms = match args.get("duration_ms") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::Integer(n)) if (0..=10_000).contains(n) => Some(*n as u64),
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "`duration_ms` must be an integer in 0..=10000".into(),
                        });
                    }
                };
                Ok(Self::BrowserKey { code, duration_ms })
            }
            "browser.scroll" | "browser_scroll" => {
                reject_unknown_keys(name, args, &["delta_x", "delta_y", "selector"])?;
                let delta_x = parse_optional_browser_delta(name, args, "delta_x")?.unwrap_or(0);
                let delta_y = parse_optional_browser_delta(name, args, "delta_y")?.unwrap_or(0);
                let selector = optional_non_empty_string(name, args, "selector")?;
                if let Some(ref sel) = selector
                    && (sel.chars().count() > 1_024 || sel.chars().any(char::is_control))
                {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "`selector` must be <= 1024 chars without control characters".into(),
                    });
                }
                Ok(Self::BrowserScroll {
                    delta_x,
                    delta_y,
                    selector,
                })
            }
            "browser.screenshot" | "browser_screenshot" => {
                reject_unknown_keys(name, args, &["output"])?;
                let output = optional_non_empty_string(name, args, "output")?;
                if let Some(ref path) = output
                    && (path.chars().count() > 1_024 || path.chars().any(char::is_control))
                {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "`output` must be <= 1024 chars without control characters".into(),
                    });
                }
                Ok(Self::BrowserScreenshot { output })
            }
            "browser.dom_snapshot" | "browser_dom_snapshot" => {
                reject_unknown_keys(name, args, &["max_chars"])?;
                let max_chars = match args.get("max_chars") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::Integer(n)) if (1..=262_144).contains(n) => Some(*n as usize),
                    Some(_) => {
                        return Err(ControlError::InvalidParams {
                            tool: name.into(),
                            message: "`max_chars` must be an integer in 1..=262144".into(),
                        });
                    }
                };
                Ok(Self::BrowserDomSnapshot { max_chars })
            }
            "browser.console_logs" | "browser_console_logs" => {
                reject_unknown_keys(name, args, &["level", "clear"])?;
                let level = match optional_non_empty_string(name, args, "level")? {
                    None => None,
                    Some(raw) => {
                        let lower = raw.to_ascii_lowercase();
                        if !matches!(lower.as_str(), "log" | "info" | "warn" | "error" | "debug") {
                            return Err(ControlError::InvalidParams {
                                tool: name.into(),
                                message: "`level` must be one of `log`, `info`, `warn`, `error`, or `debug`".into(),
                            });
                        }
                        Some(lower)
                    }
                };
                let clear = optional_bool(name, args, "clear")?.unwrap_or(false);
                Ok(Self::BrowserConsoleLogs { level, clear })
            }
            "browser.network_log" | "browser_network_log" => {
                reject_unknown_keys(name, args, &["clear"])?;
                let clear = optional_bool(name, args, "clear")?.unwrap_or(false);
                Ok(Self::BrowserNetworkLog { clear })
            }
            "browser.eval_js" | "browser_eval_js" => {
                reject_unknown_keys(name, args, &["expr"])?;
                let expr = require_non_empty_string(name, args, "expr")?;
                if expr.len() > MAX_SEND_KEYS_BYTES {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: format!("`expr` exceeds {MAX_SEND_KEYS_BYTES} bytes"),
                    });
                }
                Ok(Self::BrowserEvalJs { expr })
            }
            "quit" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::Quit)
            }
            _ => Err(ControlError::UnknownTool(name.to_string())),
        }
    }

    /// Serializes this validated command back into JSON arguments for proxying over `control.sock`.
    pub fn to_wire_params(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        match self {
            Self::GetState
            | Self::GetSettings
            | Self::ListTerminalThemes
            | Self::ListPanels
            | Self::ResetLayout
            | Self::CloseArtifact
            | Self::CloseCenterView
            | Self::GetKeepAliveStatus
            | Self::ToggleKeepAlive
            | Self::ConfirmTicketLauncher
            | Self::CancelTicketLauncher
            | Self::ListPalettes
            | Self::ListAmbients
            | Self::ListBuddySprites
            | Self::RunDebugBenchmark => {}
            Self::GetRecentLogs { limit, level } => {
                if let Some(n) = limit {
                    map.insert("limit".into(), JsonValue::Integer(*n as i64));
                }
                if let Some(lvl) = level {
                    map.insert(
                        "level".into(),
                        JsonValue::String(lvl.as_str().to_ascii_lowercase()),
                    );
                }
            }
            Self::ToggleDebugHud { open } => {
                if let Some(flag) = open {
                    map.insert("open".into(), JsonValue::Bool(*flag));
                }
            }
            Self::UpdateSettings {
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
                debug_mode,
                notifications,
                status_bar,
                terminal,
                reset_terminal_defaults,
                speak_tab_mode,
                control_tile_hidden,
                local_buddy_pack,
            } => {
                if let Some(mode) = speak_tab_mode {
                    map.insert(
                        "speak_tab_mode".into(),
                        JsonValue::String(mode.slug().into()),
                    );
                }
                if let Some(hidden) = control_tile_hidden {
                    map.insert("control_tile_hidden".into(), JsonValue::Bool(*hidden));
                }
                if let Some(pack_id) = local_buddy_pack {
                    map.insert(
                        "local_buddy_pack".into(),
                        JsonValue::String(pack_id.clone()),
                    );
                }
                if let Some(custom_id) = custom_palette_id {
                    map.insert("theme_preset".into(), JsonValue::String(custom_id.clone()));
                } else if let Some(preset) = theme_preset {
                    map.insert(
                        "theme_preset".into(),
                        JsonValue::String(preset.as_str().into()),
                    );
                }
                if let Some(color) = attention_color {
                    map.insert(
                        "attention_color".into(),
                        JsonValue::String(color.to_wire_string()),
                    );
                }
                if let Some(pack) = icon_pack {
                    map.insert("icon_pack".into(), JsonValue::String(pack.slug().into()));
                }
                if let Some(custom_buddy) = custom_buddy_id {
                    map.insert(
                        "custom_buddy_id".into(),
                        match custom_buddy {
                            Some(id) => JsonValue::String(id.clone()),
                            None => JsonValue::Null,
                        },
                    );
                }
                if *apply_to_all {
                    map.insert("apply_to_all".into(), JsonValue::Bool(true));
                }
                if let Some(show) = show_inline_buddies {
                    map.insert("show_inline_buddies".into(), JsonValue::Bool(*show));
                }
                if let Some(mode) = default_sidebar_mode {
                    map.insert(
                        "default_sidebar_mode".into(),
                        JsonValue::String(mode.slug().into()),
                    );
                }
                if let Some(font_px) = terminal_font_size_px {
                    map.insert(
                        "terminal_font_size_px".into(),
                        JsonValue::Integer(i64::from(*font_px)),
                    );
                }
                if let Some(visible) = ambient_visible {
                    map.insert("ambient_visible".into(), JsonValue::Bool(*visible));
                }
                if let Some(custom_id) = custom_ambient_id {
                    map.insert(
                        "ambient_preset".into(),
                        JsonValue::String(custom_id.clone()),
                    );
                } else if let Some(preset) = ambient_preset {
                    map.insert(
                        "ambient_preset".into(),
                        JsonValue::String(preset.slug().into()),
                    );
                }
                if let Some(skip_permissions) = dangerously_skip_permissions {
                    map.insert(
                        "dangerously_skip_permissions".into(),
                        JsonValue::Bool(*skip_permissions),
                    );
                }
                if let Some(confirm_close) = confirm_close_session {
                    map.insert(
                        "confirm_close_session".into(),
                        JsonValue::Bool(*confirm_close),
                    );
                }
                if let Some(keep_alive) = keep_alive_enabled {
                    map.insert("keep_alive_enabled".into(), JsonValue::Bool(*keep_alive));
                }
                if let Some(enabled) = debug_mode {
                    map.insert("debug_mode".into(), JsonValue::Bool(*enabled));
                }
                if let Some(enabled) = notifications.toast_enabled {
                    map.insert("toast_enabled".into(), JsonValue::Bool(enabled));
                }
                if let Some(enabled) = notifications.bell_enabled {
                    map.insert("bell_enabled".into(), JsonValue::Bool(enabled));
                }
                if let Some(enabled) = notifications.auto_dismiss {
                    map.insert("auto_dismiss".into(), JsonValue::Bool(enabled));
                }
                if let Some(secs) = notifications.auto_dismiss_secs {
                    map.insert(
                        "auto_dismiss_secs".into(),
                        JsonValue::Integer(clamp_toast_auto_dismiss_secs(secs) as i64),
                    );
                }
                if let Some(enabled) = notifications.notify_on_attention {
                    map.insert("notify_on_attention".into(), JsonValue::Bool(enabled));
                }
                if let Some(enabled) = notifications.notify_on_error {
                    map.insert("notify_on_error".into(), JsonValue::Bool(enabled));
                }
                if let Some(enabled) = notifications.notify_on_info {
                    map.insert("notify_on_info".into(), JsonValue::Bool(enabled));
                }
                if let Some(color) = notifications.toast_info_color {
                    map.insert(
                        "toast_info_color".into(),
                        JsonValue::String(color.to_wire_string()),
                    );
                }
                if let Some(color) = notifications.toast_attention_color {
                    map.insert(
                        "toast_attention_color".into(),
                        JsonValue::String(color.to_wire_string()),
                    );
                }
                if let Some(color) = notifications.toast_error_color {
                    map.insert(
                        "toast_error_color".into(),
                        JsonValue::String(color.to_wire_string()),
                    );
                }
                if let Some(color) = notifications.toast_success_color {
                    map.insert(
                        "toast_success_color".into(),
                        JsonValue::String(color.to_wire_string()),
                    );
                }
                if let Some(enabled) = status_bar.visible {
                    map.insert("status_bar_visible".into(), JsonValue::Bool(enabled));
                }
                if let Some(enabled) = status_bar.show_context_window {
                    map.insert(
                        "status_bar_show_context_window".into(),
                        JsonValue::Bool(enabled),
                    );
                }
                if let Some(enabled) = status_bar.show_5h_quota {
                    map.insert("status_bar_show_5h_quota".into(), JsonValue::Bool(enabled));
                }
                if let Some(enabled) = status_bar.show_7d_quota {
                    map.insert("status_bar_show_7d_quota".into(), JsonValue::Bool(enabled));
                }
                if let Some(enabled) = status_bar.show_pace {
                    map.insert("status_bar_show_pace".into(), JsonValue::Bool(enabled));
                }
                if let Some(enabled) = status_bar.show_subagents {
                    map.insert("status_bar_show_subagents".into(), JsonValue::Bool(enabled));
                }
                if let Some(enabled) = status_bar.show_folder {
                    map.insert("status_bar_show_folder".into(), JsonValue::Bool(enabled));
                }
                if let Some(enabled) = status_bar.show_audit_button {
                    map.insert(
                        "status_bar_show_audit_button".into(),
                        JsonValue::Bool(enabled),
                    );
                }
                if let Some(enabled) = status_bar.show_system_summary {
                    map.insert(
                        "status_bar_show_system_summary".into(),
                        JsonValue::Bool(enabled),
                    );
                }
                if *reset_terminal_defaults {
                    map.insert("reset_terminal_defaults".into(), JsonValue::Bool(true));
                }
                if !terminal.is_empty() {
                    map.insert(
                        "terminal".into(),
                        JsonValue::Object(terminal_settings_update_to_json_map(terminal)),
                    );
                }
            }
            Self::AddRemoteHost { config } => {
                map.insert(
                    "host_id".into(),
                    JsonValue::String(config.id.as_str().into()),
                );
                map.insert(
                    "ssh_alias".into(),
                    JsonValue::String(config.ssh_alias.clone()),
                );
                map.insert("label".into(), JsonValue::String(config.label.clone()));
                map.insert(
                    "tmux_session".into(),
                    JsonValue::String(config.tmux_session.clone()),
                );
                if let Some(dir) = &config.default_working_directory {
                    map.insert(
                        "default_working_directory".into(),
                        JsonValue::String(dir.clone()),
                    );
                }
            }
            Self::RemoveRemoteHost { host_id } => {
                map.insert("host_id".into(), JsonValue::String(host_id.as_str().into()));
                map.insert("confirm".into(), JsonValue::Bool(true));
            }
            Self::ManageAddon { addon, action } => {
                map.insert("addon".into(), JsonValue::String(addon.slug().into()));
                map.insert("action".into(), JsonValue::String(action.slug().into()));
                if *action == AddonLifecycleAction::Uninstall {
                    map.insert("confirm".into(), JsonValue::Bool(true));
                }
            }
            Self::ImportGhosttyConfig {
                path,
                content,
                dry_run,
            } => {
                if let Some(file_path) = path {
                    map.insert("path".into(), JsonValue::String(file_path.clone()));
                }
                if let Some(raw_content) = content {
                    map.insert("content".into(), JsonValue::String(raw_content.clone()));
                }
                if *dry_run {
                    map.insert("dry_run".into(), JsonValue::Bool(true));
                }
            }
            Self::SendToast {
                kind,
                title,
                body,
                session_id,
                action,
                action_label,
            } => {
                map.insert("kind".into(), JsonValue::String(kind.as_str().into()));
                map.insert("title".into(), JsonValue::String(title.clone()));
                if let Some(body_text) = body {
                    map.insert("body".into(), JsonValue::String(body_text.clone()));
                }
                if let Some(sid) = session_id {
                    map.insert("session_id".into(), session_id_to_json(*sid));
                }
                if let Some(act) = action {
                    map.insert("action".into(), JsonValue::String(act.as_str().into()));
                }
                if let Some(label) = action_label {
                    map.insert("action_label".into(), JsonValue::String(label.clone()));
                }
            }
            Self::DismissToasts { toast_id } => {
                if let Some(id) = toast_id {
                    map.insert(
                        "toast_id".into(),
                        JsonValue::Integer(id.as_u64().min(i64::MAX as u64) as i64),
                    );
                }
            }
            Self::NavigateUi { target } => {
                map.insert(
                    "target".into(),
                    JsonValue::String(target.target_wire_name().into()),
                );
                map.insert(
                    "action".into(),
                    JsonValue::String(target.action_wire_name().into()),
                );
                match target {
                    UiNavigationTarget::Settings {
                        tab: Some(settings_tab),
                        ..
                    } => {
                        map.insert("tab".into(), JsonValue::String(settings_tab.slug().into()));
                    }
                    UiNavigationTarget::TicketDetail {
                        ticket_id: Some(id),
                        ..
                    }
                    | UiNavigationTarget::RunbookPopover {
                        ticket_id: Some(id),
                        ..
                    } => {
                        map.insert("ticket_id".into(), JsonValue::String(id.as_str().into()));
                    }
                    UiNavigationTarget::CommandPalette {
                        query: Some(text), ..
                    } => {
                        map.insert("query".into(), JsonValue::String(text.clone()));
                    }
                    UiNavigationTarget::IconPicker {
                        session_id: Some(id),
                        ..
                    } => {
                        map.insert("session_id".into(), session_id_to_json(*id));
                    }
                    _ => {}
                }
            }
            Self::CaptureScreenshot {
                window,
                open,
                output,
            } => {
                map.insert("window".into(), JsonValue::String(window.as_str().into()));
                if *open {
                    map.insert("open".into(), JsonValue::Bool(true));
                }
                if let Some(path) = output {
                    map.insert("output".into(), JsonValue::String(path.clone()));
                }
            }
            Self::TogglePanel { slot } => {
                map.insert("slot".into(), JsonValue::String(slot.as_str().into()));
            }
            Self::RequestLidSleepApproval => {}
            Self::SetTicketFilter { filter } => {
                map.insert("filter".into(), JsonValue::String(filter.as_str().into()));
            }
            Self::FocusTicket {
                ticket_id,
                activate,
            } => {
                map.insert(
                    "ticket_id".into(),
                    JsonValue::String(ticket_id.as_str().to_string()),
                );
                if !*activate {
                    map.insert("activate".into(), JsonValue::Bool(false));
                }
            }
            Self::OpenTicketLauncher { ticket_id } => {
                map.insert(
                    "ticket_id".into(),
                    JsonValue::String(ticket_id.as_str().to_string()),
                );
            }
            Self::SelectLauncherHost { host_id } => {
                map.insert("host_id".into(), JsonValue::String(host_id.to_string()));
            }
            Self::SelectLauncherAgent { agent } => {
                map.insert("agent".into(), JsonValue::String(agent.clone()));
            }
            Self::OpenArtifact { target, title } => {
                map.insert("target".into(), JsonValue::String(target.clone()));
                if let Some(title) = title {
                    map.insert("title".into(), JsonValue::String(title.clone()));
                }
            }
            Self::OpenUiSurface { target } => {
                map.insert("surface".into(), target.surface.to_json());
                if let Some(path) = &target.path {
                    map.insert("path".into(), JsonValue::String(path.clone()));
                }
            }
            Self::OpenSuite {
                suite,
                workspace,
                folder_name,
            } => {
                map.insert("suite".into(), JsonValue::String(suite.clone()));
                if let Some(workspace) = workspace {
                    map.insert("workspace".into(), JsonValue::String(workspace.clone()));
                }
                if let Some(folder_name) = folder_name {
                    map.insert("folder_name".into(), JsonValue::String(folder_name.clone()));
                }
            }
            Self::CloseUiSurface { surface, all } => {
                if *all {
                    map.insert("all".into(), JsonValue::Bool(true));
                } else if let Some(surface) = surface {
                    map.insert("surface".into(), JsonValue::String(surface.clone()));
                }
            }
            Self::RegisterWasmPanel {
                id,
                path,
                title,
                open,
            } => {
                map.insert("id".into(), JsonValue::String(id.clone()));
                map.insert("path".into(), JsonValue::String(path.clone()));
                if let Some(title) = title {
                    map.insert("title".into(), JsonValue::String(title.clone()));
                }
                map.insert("open".into(), JsonValue::Bool(*open));
            }
            Self::ReloadPanel { panel_id } => {
                if let Some(panel_id) = panel_id {
                    map.insert("panel_id".into(), JsonValue::String(panel_id.clone()));
                }
            }
            Self::SetLayout {
                preset,
                sidebar,
                buddies_sliver,
                tickets,
                artifact,
            } => {
                if let Some(preset) = preset {
                    map.insert("preset".into(), JsonValue::String(preset.as_str().into()));
                }
                if let Some(val) = sidebar {
                    map.insert("sidebar".into(), JsonValue::Bool(*val));
                }
                if let Some(val) = buddies_sliver {
                    map.insert("buddies_sliver".into(), JsonValue::Bool(*val));
                }
                if let Some(val) = tickets {
                    map.insert("tickets".into(), JsonValue::Bool(*val));
                }
                if let Some(val) = artifact {
                    map.insert("artifact".into(), JsonValue::Bool(*val));
                }
            }
            Self::SetTheme {
                preset,
                custom_palette_id,
                overrides,
            } => {
                if let Some(custom_id) = custom_palette_id {
                    map.insert("preset".into(), JsonValue::String(custom_id.clone()));
                } else if let Some(preset) = preset {
                    map.insert("preset".into(), JsonValue::String(preset.as_str().into()));
                }
                if !overrides.is_empty() {
                    map.insert(
                        "overrides".into(),
                        JsonValue::Object(overrides.to_json_object()),
                    );
                }
            }
            Self::CreatePalette { palette, activate } => {
                map.insert("id".into(), JsonValue::String(palette.id.clone()));
                map.insert("label".into(), JsonValue::String(palette.label.clone()));
                map.insert("colors".into(), palette.colors.to_json());
                if *activate {
                    map.insert("activate".into(), JsonValue::Bool(true));
                }
            }
            Self::DeletePalette { id }
            | Self::DeleteAmbient { id }
            | Self::DeleteBuddySprite { id } => {
                map.insert("id".into(), JsonValue::String(id.clone()));
            }
            Self::CreateAmbient { spec, activate } => {
                if let JsonValue::Object(mut obj) = spec.to_json() {
                    obj.remove("version");
                    map.extend(obj);
                }
                if *activate {
                    map.insert("activate".into(), JsonValue::Bool(true));
                }
            }
            Self::CreateBuddySprite {
                id,
                label,
                description,
                states,
                session_id,
                apply_to_all,
            } => {
                map.insert("id".into(), JsonValue::String(id.clone()));
                if let Some(lbl) = label {
                    map.insert("label".into(), JsonValue::String(lbl.clone()));
                }
                if let Some(desc) = description {
                    map.insert("description".into(), JsonValue::String(desc.clone()));
                }
                let mut frames_obj = BTreeMap::new();
                for (state, inputs) in states {
                    frames_obj.insert(
                        state.as_str().into(),
                        JsonValue::Array(
                            inputs.iter().map(CustomBuddyFrameInput::to_json).collect(),
                        ),
                    );
                }
                map.insert("frames".into(), JsonValue::Object(frames_obj));
                if let Some(sid) = session_id {
                    map.insert("session_id".into(), session_id_to_json(*sid));
                }
                if *apply_to_all {
                    map.insert("apply_to_all".into(), JsonValue::Bool(true));
                }
            }
            Self::SetBuddySprite { session_id, sprite } => {
                map.insert("session_id".into(), session_id_to_json(*session_id));
                match sprite {
                    BuddySpriteCommand::Species(species) => {
                        map.insert("species".into(), JsonValue::String(species.slug().into()));
                    }
                    BuddySpriteCommand::Icon(icon) => {
                        map.insert("icon".into(), JsonValue::String(icon.wire_id()));
                    }
                    BuddySpriteCommand::CustomBuddy { id } => {
                        map.insert("custom_buddy_id".into(), JsonValue::String(id.clone()));
                    }
                    BuddySpriteCommand::CustomRgba {
                        width,
                        height,
                        rgba_base64,
                        ..
                    } => {
                        let mut custom = BTreeMap::new();
                        custom.insert("width".into(), JsonValue::Integer(i64::from(*width)));
                        custom.insert("height".into(), JsonValue::Integer(i64::from(*height)));
                        custom.insert("rgba_base64".into(), JsonValue::String(rgba_base64.clone()));
                        map.insert("custom_rgba".into(), JsonValue::Object(custom));
                    }
                    BuddySpriteCommand::Clear => {
                        map.insert("clear".into(), JsonValue::Bool(true));
                    }
                }
            }
            Self::SetBuddyNote { session_id, note } => {
                map.insert("session_id".into(), session_id_to_json(*session_id));
                match note {
                    Some(text) => map.insert("note".into(), JsonValue::String(text.clone())),
                    None => map.insert("note".into(), JsonValue::Null),
                };
            }
            Self::RenameSession { session_id, title } => {
                map.insert("session_id".into(), session_id_to_json(*session_id));
                map.insert("title".into(), JsonValue::String(title.clone()));
            }
            Self::ListSessions { host_id, status } => {
                if let Some(host_id) = host_id {
                    map.insert("host_id".into(), JsonValue::String(host_id.to_string()));
                }
                if let Some(status) = status {
                    map.insert("status".into(), JsonValue::String(status.as_str().into()));
                }
            }
            Self::GetSessionStatus { session_id } => {
                map.insert("session_id".into(), session_id_to_json(*session_id));
            }
            Self::RegisterExternalAppSession {
                title,
                bundle_id,
                app_name,
                pid,
                surface,
                window_key,
                folder,
                adopt_session_id,
            } => {
                map.insert("title".into(), JsonValue::String(title.clone()));
                if let Some(bundle_id) = bundle_id {
                    map.insert("bundle_id".into(), JsonValue::String(bundle_id.clone()));
                }
                if let Some(app_name) = app_name {
                    map.insert("app_name".into(), JsonValue::String(app_name.clone()));
                }
                if let Some(pid) = pid {
                    map.insert("pid".into(), JsonValue::Integer(i64::from(*pid)));
                }
                if let Some(surface) = surface {
                    map.insert(
                        "surface".into(),
                        JsonValue::String(ExternalAppTarget::format_surface_spec(surface)),
                    );
                }
                if let Some(window_key) = window_key {
                    map.insert("window_key".into(), JsonValue::String(window_key.clone()));
                }
                if let Some(folder) = folder {
                    map.insert("folder".into(), JsonValue::String(folder.clone()));
                }
                if let Some(adopt_id) = adopt_session_id {
                    map.insert("adopt_session_id".into(), session_id_to_json(*adopt_id));
                }
            }
            Self::ReleaseExternalAppSession { session_id } => {
                map.insert("session_id".into(), session_id_to_json(*session_id));
            }
            Self::SetSessionStatus {
                session_id,
                status,
                subtitle,
                indicator,
            } => {
                map.insert("session_id".into(), session_id_to_json(*session_id));
                map.insert("status".into(), JsonValue::String(status.as_str().into()));
                if let Some(subtitle) = subtitle {
                    map.insert("subtitle".into(), JsonValue::String(subtitle.clone()));
                }
                if let Some(indicator) = indicator {
                    map.insert(
                        "indicator".into(),
                        JsonValue::String(indicator.as_str().into()),
                    );
                }
            }
            Self::GetSessionStageRect { session_id } => {
                map.insert("session_id".into(), session_id_to_json(*session_id));
            }
            Self::ListConfiguredApps => {}
            Self::LaunchConfiguredApp { app_id } => {
                map.insert("app_id".into(), JsonValue::String(app_id.clone()));
            }
            Self::ListPresets => {}
            Self::LaunchPreset { slug } => {
                map.insert("slug".into(), JsonValue::String(slug.clone()));
            }
            Self::SavePreset { slug, label } => {
                map.insert("slug".into(), JsonValue::String(slug.clone()));
                if let Some(label) = label {
                    map.insert("label".into(), JsonValue::String(label.clone()));
                }
            }
            Self::FocusSession { target, activate } => {
                match target {
                    FocusTarget::SessionId(session_id) => {
                        map.insert("session_id".into(), session_id_to_json(*session_id));
                    }
                    FocusTarget::Index(index) => {
                        let wire_idx = i64::try_from(*index).unwrap_or(i64::MAX);
                        map.insert("index".into(), JsonValue::Integer(wire_idx));
                    }
                }
                // Omit default `activate: true` on the wire so newer CLI clients remain compatible with older listeners.
                if !*activate {
                    map.insert("activate".into(), JsonValue::Bool(false));
                }
            }
            Self::CycleSession {
                direction,
                activate,
            } => {
                map.insert(
                    "direction".into(),
                    JsonValue::String(direction.as_str().into()),
                );
                if !*activate {
                    map.insert("activate".into(), JsonValue::Bool(false));
                }
            }
            Self::FocusNextAttention { activate } => {
                if !*activate {
                    map.insert("activate".into(), JsonValue::Bool(false));
                }
            }
            Self::Activate => {}
            Self::ListTickets { state, repository } => {
                if let Some(state) = state {
                    map.insert("state".into(), JsonValue::String(state.as_str().into()));
                }
                if let Some(repo) = repository {
                    map.insert("repository".into(), JsonValue::String(repo.full_name()));
                }
            }
            Self::CreateSession {
                host_id,
                title,
                working_directory,
                program,
                args,
                agent_profile,
                folder_id,
                activate,
            } => {
                if let Some(host_id) = host_id {
                    map.insert("host_id".into(), JsonValue::String(host_id.to_string()));
                }
                if let Some(title) = title {
                    map.insert("title".into(), JsonValue::String(title.clone()));
                }
                if let Some(dir) = working_directory {
                    map.insert("working_directory".into(), JsonValue::String(dir.clone()));
                }
                if let Some(program) = program {
                    map.insert("program".into(), JsonValue::String(program.clone()));
                }
                if !args.is_empty() {
                    map.insert(
                        "args".into(),
                        JsonValue::Array(args.iter().cloned().map(JsonValue::String).collect()),
                    );
                }
                if let Some(agent_profile) = agent_profile {
                    map.insert(
                        "agent_profile".into(),
                        JsonValue::String(agent_profile.clone()),
                    );
                }
                if let Some(folder_id) = folder_id {
                    map.insert("folder_id".into(), JsonValue::String(folder_id.clone()));
                }
                // Omit default `activate: true` on the wire so newer CLI clients remain compatible with older listeners.
                if !*activate {
                    map.insert("activate".into(), JsonValue::Bool(false));
                }
            }
            Self::CloseSession { session_id } => {
                if let Some(session_id) = session_id {
                    map.insert("session_id".into(), session_id_to_json(*session_id));
                }
            }
            Self::DispatchTicket {
                ticket_id,
                host_id,
                agent,
            } => {
                map.insert(
                    "ticket_id".into(),
                    JsonValue::String(ticket_id.as_str().to_string()),
                );
                if let Some(host_id) = host_id {
                    map.insert("host_id".into(), JsonValue::String(host_id.to_string()));
                }
                if let Some(agent) = agent {
                    map.insert("agent".into(), JsonValue::String(agent.clone()));
                }
            }
            Self::SendKeys {
                session_id,
                text,
                keys,
                enter,
                bracketed_paste,
            } => {
                if let Some(session_id) = session_id {
                    map.insert("session_id".into(), session_id_to_json(*session_id));
                }
                if !text.is_empty() || keys.is_empty() {
                    map.insert("text".into(), JsonValue::String(text.clone()));
                }
                if !keys.is_empty() {
                    map.insert(
                        "keys".into(),
                        JsonValue::Array(keys.iter().cloned().map(JsonValue::String).collect()),
                    );
                }
                map.insert("enter".into(), JsonValue::Bool(*enter));
                map.insert("bracketed_paste".into(), JsonValue::Bool(*bracketed_paste));
            }
            Self::ReadTerminal {
                session_id,
                scrollback_lines,
                offset,
                format,
                copy_to_clipboard,
            } => {
                if let Some(session_id) = session_id {
                    map.insert("session_id".into(), session_id_to_json(*session_id));
                }
                if let Some(lines) = scrollback_lines {
                    map.insert(
                        "scrollback_lines".into(),
                        JsonValue::Integer(i64::try_from(*lines).unwrap_or(i64::MAX)),
                    );
                }
                if let Some(off) = offset {
                    map.insert(
                        "offset".into(),
                        JsonValue::Integer(i64::try_from(*off).unwrap_or(i64::MAX)),
                    );
                }
                if *format != TerminalOutputFormat::Plain {
                    map.insert("format".into(), JsonValue::String(format.as_str().into()));
                }
                if *copy_to_clipboard {
                    map.insert("copy_to_clipboard".into(), JsonValue::Bool(true));
                }
            }
            Self::CreateFolder { name, session_id } => {
                if let Some(name) = name {
                    map.insert("name".into(), JsonValue::String(name.clone()));
                }
                if let Some(session_id) = session_id {
                    map.insert("session_id".into(), session_id_to_json(*session_id));
                }
            }
            Self::RenameFolder { folder_id, name } => {
                map.insert("folder_id".into(), JsonValue::String(folder_id.clone()));
                map.insert("name".into(), JsonValue::String(name.clone()));
            }
            Self::SetFolderCollapsed {
                folder_id,
                collapsed,
            } => {
                map.insert("folder_id".into(), JsonValue::String(folder_id.clone()));
                map.insert("collapsed".into(), JsonValue::Bool(*collapsed));
            }
            Self::MoveSessionToFolder {
                session_id,
                folder_id,
            } => {
                map.insert("session_id".into(), session_id_to_json(*session_id));
                map.insert(
                    "folder_id".into(),
                    optional_str_to_json(folder_id.as_deref()),
                );
            }
            Self::UngroupFolder { folder_id } | Self::CloseFolder { folder_id } => {
                map.insert("folder_id".into(), JsonValue::String(folder_id.clone()));
            }
            Self::ReorderSidebarItems {
                session_ids,
                folder_ids,
            } => {
                if let Some(ids) = session_ids {
                    map.insert(
                        "session_ids".into(),
                        JsonValue::Array(ids.iter().copied().map(session_id_to_json).collect()),
                    );
                }
                if let Some(ids) = folder_ids {
                    map.insert(
                        "folder_ids".into(),
                        JsonValue::Array(ids.iter().cloned().map(JsonValue::String).collect()),
                    );
                }
            }
            Self::AttachTmuxPane {
                host_id,
                tmux_pane_id,
            } => {
                map.insert("host_id".into(), JsonValue::String(host_id.to_string()));
                map.insert(
                    "tmux_pane_id".into(),
                    JsonValue::String(tmux_pane_id.clone()),
                );
            }
            Self::ReopenClosedSession {
                index,
                tmux_pane_id,
                title,
            }
            | Self::DeleteSessionHistoryEntry {
                index,
                tmux_pane_id,
                title,
            } => {
                if let Some(idx) = index {
                    map.insert(
                        "index".into(),
                        JsonValue::Integer(i64::try_from(*idx).unwrap_or(i64::MAX)),
                    );
                }
                if let Some(pane) = tmux_pane_id {
                    map.insert("tmux_pane_id".into(), JsonValue::String(pane.clone()));
                }
                if let Some(title) = title {
                    map.insert("title".into(), JsonValue::String(title.clone()));
                }
            }
            Self::DeletePreset { slug } => {
                map.insert("slug".into(), JsonValue::String(slug.clone()));
            }
            Self::ClearScrollback { role } => {
                if *role != TerminalRoleTarget::Center {
                    map.insert("role".into(), JsonValue::String(role.as_str().into()));
                }
            }
            Self::CopyTerminalScreen {
                session_id,
                role,
                format,
            } => {
                if let Some(session_id) = session_id {
                    map.insert("session_id".into(), session_id_to_json(*session_id));
                }
                if *role != TerminalRoleTarget::Center {
                    map.insert("role".into(), JsonValue::String(role.as_str().into()));
                }
                if *format != TerminalOutputFormat::Plain {
                    map.insert("format".into(), JsonValue::String(format.as_str().into()));
                }
            }
            Self::ShareArtifactGist { path, title } => {
                if let Some(path) = path {
                    map.insert("path".into(), JsonValue::String(path.clone()));
                }
                if let Some(title) = title {
                    map.insert("title".into(), JsonValue::String(title.clone()));
                }
            }
            Self::OpenArtifactInBrowser { path } => {
                if let Some(path) = path {
                    map.insert("path".into(), JsonValue::String(path.clone()));
                }
            }
            Self::OpenSampleArtifact { kind } => {
                map.insert("kind".into(), JsonValue::String(kind.as_str().into()));
            }
            Self::SelectSpeakTab { tab } => {
                map.insert("tab".into(), JsonValue::String(tab.as_str().into()));
            }
            Self::OpenSpeakTranscript { id } => {
                map.insert("id".into(), JsonValue::String(id.clone()));
            }
            Self::InsertSpeakTranscript { text, id } => {
                if let Some(text) = text {
                    map.insert("text".into(), JsonValue::String(text.clone()));
                }
                if let Some(id) = id {
                    map.insert("id".into(), JsonValue::String(id.clone()));
                }
            }
            Self::SelectSystemMonitorHost { host_id } => {
                map.insert("host_id".into(), JsonValue::String(host_id.to_string()));
            }
            Self::PreviewAmbient {
                preset,
                custom_ambient_id,
            } => {
                if let Some(preset) = preset {
                    map.insert("preset".into(), JsonValue::String(preset.slug().into()));
                }
                if let Some(id) = custom_ambient_id {
                    map.insert("custom_ambient_id".into(), JsonValue::String(id.clone()));
                }
            }
            Self::ToggleDrawerSection { drawer, session_id } => {
                map.insert("drawer".into(), JsonValue::String(drawer.as_str().into()));
                map.insert("session_id".into(), session_id_to_json(*session_id));
            }
            Self::ListAgentProfiles
            | Self::ListUnattachedTmuxPanes
            | Self::ListSessionHistory
            | Self::ClearSessionHistory
            | Self::ClearAllSessions
            | Self::RefreshAll
            | Self::RefreshTickets
            | Self::RefreshArtifacts
            | Self::RefreshSystemMonitor
            | Self::ShowTerminalKeepTabs
            | Self::EnsureHelperSession
            | Self::RestartHelperSession
            | Self::LaunchSpeak
            | Self::RefreshSpeakTranscripts
            | Self::CloseSpeakTranscript
            | Self::NudgeDailyAudit
            | Self::ListLocalBuddyPacks
            | Self::ClearAmbientPreview
            | Self::NextAmbientPreset
            | Self::CyclePanelLayout
            | Self::DismissTicketDispatchNotice => {}
            Self::RequestOrchestrate { reason } => {
                if let Some(reason) = reason {
                    map.insert("reason".into(), JsonValue::String(reason.clone()));
                }
            }
            Self::GetApproval { approval_id } => {
                map.insert("approval_id".into(), JsonValue::String(approval_id.clone()));
            }
            Self::BrowserNavigate { url, title } => {
                map.insert("url".into(), JsonValue::String(url.clone()));
                if let Some(title) = title {
                    map.insert("title".into(), JsonValue::String(title.clone()));
                }
            }
            Self::BrowserReload | Self::BrowserBack | Self::BrowserForward => {}
            Self::BrowserClick { selector, x, y } => {
                if let Some(selector) = selector {
                    map.insert("selector".into(), JsonValue::String(selector.clone()));
                }
                if let Some(x) = x {
                    map.insert("x".into(), JsonValue::Integer(*x));
                }
                if let Some(y) = y {
                    map.insert("y".into(), JsonValue::Integer(*y));
                }
            }
            Self::BrowserType { text, selector } => {
                map.insert("text".into(), JsonValue::String(text.clone()));
                if let Some(selector) = selector {
                    map.insert("selector".into(), JsonValue::String(selector.clone()));
                }
            }
            Self::BrowserKey { code, duration_ms } => {
                map.insert("code".into(), JsonValue::String(code.clone()));
                if let Some(duration_ms) = duration_ms {
                    map.insert("duration_ms".into(), JsonValue::Integer(*duration_ms as i64));
                }
            }
            Self::BrowserScroll {
                delta_x,
                delta_y,
                selector,
            } => {
                map.insert("delta_x".into(), JsonValue::Integer(*delta_x));
                map.insert("delta_y".into(), JsonValue::Integer(*delta_y));
                if let Some(selector) = selector {
                    map.insert("selector".into(), JsonValue::String(selector.clone()));
                }
            }
            Self::BrowserScreenshot { output } => {
                if let Some(output) = output {
                    map.insert("output".into(), JsonValue::String(output.clone()));
                }
            }
            Self::BrowserDomSnapshot { max_chars } => {
                if let Some(max_chars) = max_chars {
                    map.insert("max_chars".into(), JsonValue::Integer(*max_chars as i64));
                }
            }
            Self::BrowserConsoleLogs { level, clear } => {
                if let Some(level) = level {
                    map.insert("level".into(), JsonValue::String(level.clone()));
                }
                if *clear {
                    map.insert("clear".into(), JsonValue::Bool(true));
                }
            }
            Self::BrowserNetworkLog { clear } => {
                if *clear {
                    map.insert("clear".into(), JsonValue::Bool(true));
                }
            }
            Self::BrowserEvalJs { expr } => {
                map.insert("expr".into(), JsonValue::String(expr.clone()));
            }
            Self::Quit => {}
        }
        JsonValue::Object(map)
    }
}

/// Validates that a custom WASM Panel `id` does not shadow a built-in Panel and uses 1..=64 ASCII `[A-Za-z0-9_-]` chars (`RULE-027`).
pub fn validate_wasm_panel_id(id: &str) -> Result<(), ControlError> {
    let lower = id.to_ascii_lowercase();
    if RESERVED_PANEL_IDS.contains(&lower.as_str()) {
        return Err(ControlError::InvalidParams {
            tool: "register_wasm_panel".into(),
            message: format!("`id` `{id}` is reserved for a built-in Panel"),
        });
    }
    if id.is_empty()
        || id.len() > MAX_WASM_PANEL_ID_LEN
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(ControlError::InvalidParams {
            tool: "register_wasm_panel".into(),
            message: format!(
                "`id` must be 1..={MAX_WASM_PANEL_ID_LEN} ASCII alphanumeric, '-', or '_' characters"
            ),
        });
    }
    Ok(())
}

/// Rejects any argument key not listed in `allowed` with `ControlError::InvalidParams`.
fn reject_unknown_keys(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    allowed: &[&str],
) -> Result<(), ControlError> {
    for key in args.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ControlError::InvalidParams {
                tool: tool.into(),
                message: format!("unknown parameter `{key}`"),
            });
        }
    }
    Ok(())
}

/// Extracts and trims a required non-empty string field `key`, returning `InvalidParams` if absent, non-string, or blank.
fn require_non_empty_string(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<String, ControlError> {
    let Some(value) = args.get(key).and_then(JsonValue::as_str) else {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("missing required string field `{key}`"),
        });
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` cannot be empty"),
        });
    }
    Ok(trimmed.to_string())
}

/// Extracts an optional non-empty string field `key` (`None`/`null` -> `Ok(None)`), failing on blank or non-string values.
fn optional_non_empty_string(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<String>, ControlError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(value)) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err(ControlError::InvalidParams {
                    tool: tool.into(),
                    message: format!("field `{key}` cannot be empty"),
                });
            }
            Ok(Some(trimmed.to_string()))
        }
        Some(_) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` must be a string"),
        }),
    }
}

/// Requires `confirm: true` for a destructive tool, mirroring the CLI `--yes` flag.
fn require_confirm(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    why: &str,
) -> Result<(), ControlError> {
    if optional_bool(tool, args, "confirm")? == Some(true) {
        return Ok(());
    }
    Err(ControlError::InvalidParams {
        tool: tool.into(),
        message: format!("{why}; pass `confirm: true` (CLI: `--yes`) to proceed"),
    })
}

/// Returns `true` when `raw` is a plain token of ASCII letters, digits and `extra` bytes, not starting with `-`.
fn is_plain_token(raw: &str, extra: &[u8]) -> bool {
    !raw.is_empty()
        && !raw.starts_with('-')
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || extra.contains(&byte))
}

/// Builds a remote Host config from control RPC input, stricter than `mux.toml` so no shell metacharacter ever reaches `ssh` or remote `tmux`.
fn build_rpc_remote_host_config(
    host_id: &str,
    ssh_alias: &str,
    label: Option<&str>,
    tmux_session: Option<&str>,
    default_working_directory: Option<&str>,
) -> Result<RemoteHostConfig, String> {
    if !is_plain_token(ssh_alias, b"._-@:") {
        return Err(format!(
            "`ssh_alias` `{ssh_alias}` must be an ssh config alias or [user@]host using only letters, digits, '.', '_', '-', '@', ':' and not start with '-'"
        ));
    }
    if let Some(session) = tmux_session
        && !is_plain_token(session, b"_-")
    {
        return Err(format!(
            "`tmux_session` `{session}` must use only letters, digits, '_', '-' and not start with '-'"
        ));
    }
    if let Some(dir) = default_working_directory
        && !(dir.starts_with('/') || dir == "~" || dir.starts_with("~/"))
    {
        return Err(format!(
            "`default_working_directory` `{dir}` must be absolute or start with `~/`"
        ));
    }
    let mut config =
        RemoteHostConfig::new(HostId::new(host_id), label.unwrap_or(host_id), ssh_alias)
            .map_err(|err| err.to_string())?;
    if let Some(session) = tmux_session {
        config.tmux_session = session.to_string();
    }
    config.default_working_directory = default_working_directory.map(str::to_string);
    config.validate().map_err(|err| err.to_string())?;
    Ok(config)
}

/// Extracts a required boolean field `key`, failing with `InvalidParams` when absent or non-boolean.
fn require_bool(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<bool, ControlError> {
    match args.get(key) {
        Some(JsonValue::Bool(flag)) => Ok(*flag),
        _ => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` must be a boolean"),
        }),
    }
}

/// Extracts an optional bounded non-negative integer field `key` in `[min, max]`.
fn optional_usize_in_range(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
    min: usize,
    max: usize,
) -> Result<Option<usize>, ControlError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Integer(raw)) => {
            if *raw < 0 {
                return Err(ControlError::InvalidParams {
                    tool: tool.into(),
                    message: format!("field `{key}` must be between {min} and {max} (got {raw})"),
                });
            }
            let parsed = usize::try_from(*raw).map_err(|_| ControlError::InvalidParams {
                tool: tool.into(),
                message: format!("field `{key}` must be between {min} and {max} (got {raw})"),
            })?;
            if parsed < min || parsed > max {
                return Err(ControlError::InvalidParams {
                    tool: tool.into(),
                    message: format!(
                        "field `{key}` must be between {min} and {max} (got {parsed})"
                    ),
                });
            }
            Ok(Some(parsed))
        }
        Some(_) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` must be an integer between {min} and {max}"),
        }),
    }
}

/// Extracts an optional array of unique positive `SessionId` integers.
fn optional_session_id_array(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<Vec<SessionId>>, ControlError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let raw = item.as_u64().ok_or_else(|| ControlError::InvalidParams {
                    tool: tool.into(),
                    message: format!(
                        "field `{key}` must be an array of positive integer session IDs"
                    ),
                })?;
                if raw == 0 {
                    return Err(ControlError::InvalidParams {
                        tool: tool.into(),
                        message: format!("field `{key}` cannot contain session_id 0"),
                    });
                }
                let id = SessionId::new(raw);
                if out.contains(&id) {
                    return Err(ControlError::InvalidParams {
                        tool: tool.into(),
                        message: format!("field `{key}` contains duplicate session_id {raw}"),
                    });
                }
                out.push(id);
            }
            Ok(Some(out))
        }
        Some(_) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` must be an array of session IDs"),
        }),
    }
}

/// Extracts an optional array of unique non-empty strings.
fn optional_non_empty_string_array(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<Vec<String>>, ControlError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let raw = item.as_str().ok_or_else(|| ControlError::InvalidParams {
                    tool: tool.into(),
                    message: format!("field `{key}` must be an array of non-empty strings"),
                })?;
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(ControlError::InvalidParams {
                        tool: tool.into(),
                        message: format!("field `{key}` cannot contain empty strings"),
                    });
                }
                if out.iter().any(|existing: &String| existing == trimmed) {
                    return Err(ControlError::InvalidParams {
                        tool: tool.into(),
                        message: format!("field `{key}` contains duplicate id `{trimmed}`"),
                    });
                }
                out.push(trimmed.to_string());
            }
            Ok(Some(out))
        }
        Some(_) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` must be an array of strings"),
        }),
    }
}

/// Extracts an optional boolean field `key` (`None`/`null` -> `Ok(None)`), failing with `InvalidParams` on other types.
fn optional_bool(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<bool>, ControlError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Bool(flag)) => Ok(Some(*flag)),
        Some(_) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` must be a boolean"),
        }),
    }
}

/// Extracts an optional non-negative viewport coordinate (`0..=16384`) for `browser.click`.
fn parse_optional_browser_coord(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<i64>, ControlError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Integer(n)) if (0..=16_384).contains(n) => Ok(Some(*n)),
        Some(JsonValue::Float(f)) if f.is_finite() && (0.0..=16_384.0).contains(f) => {
            Ok(Some(f.round() as i64))
        }
        Some(_) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` must be a number in 0..=16384"),
        }),
    }
}

/// Extracts an optional scroll delta (`-100000..=100000`) for `browser.scroll`.
fn parse_optional_browser_delta(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<i64>, ControlError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Integer(n)) if (-100_000..=100_000).contains(n) => Ok(Some(*n)),
        Some(JsonValue::Float(f)) if f.is_finite() && (-100_000.0..=100_000.0).contains(f) => {
            Ok(Some(f.round() as i64))
        }
        Some(_) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` must be a number in -100000..=100000"),
        }),
    }
}

/// Extracts an optional `#RRGGBB`/swatch/`"default"`/`null` color override field `key` (`RULE-027`).
fn optional_color_update(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<AttentionColorUpdate>, ControlError> {
    match args.get(key) {
        None => Ok(None),
        Some(JsonValue::Null) => Ok(Some(AttentionColorUpdate::Default)),
        Some(JsonValue::String(raw)) => Ok(Some(parse_attention_color_spec(tool, raw)?)),
        Some(_) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("`{key}` must be a #RRGGBB/swatch/default string or null"),
        }),
    }
}

/// Merges one optional status-bar boolean from flat (`status_bar_*`) and nested (`status_bar.*`) keys, rejecting duplicates (`PROG-064`).
fn merge_status_bar_bool(
    tool: &str,
    flat_key: &str,
    nested_key: &str,
    flat_val: Option<bool>,
    nested_map: Option<&BTreeMap<String, JsonValue>>,
) -> Result<Option<bool>, ControlError> {
    let nested_val = match nested_map {
        Some(obj) => optional_bool(tool, obj, nested_key)?,
        None => None,
    };
    match (flat_val, nested_val) {
        (Some(_), Some(_)) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("cannot specify both `{flat_key}` and `status_bar.{nested_key}`"),
        }),
        (Some(v), None) | (None, Some(v)) => Ok(Some(v)),
        (None, None) => Ok(None),
    }
}

/// Parses and validates `StatusBarSettingsUpdate` from flat `status_bar_*` keys and/or an optional nested `status_bar` object.
fn parse_status_bar_settings_update(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
) -> Result<StatusBarSettingsUpdate, ControlError> {
    let nested_map = match args.get("status_bar") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::Object(map)) => {
            reject_unknown_keys(
                tool,
                map,
                &[
                    "visible",
                    "show_context_window",
                    "show_5h_quota",
                    "show_7d_quota",
                    "show_pace",
                    "show_subagents",
                    "show_folder",
                    "show_audit_button",
                    "show_system_summary",
                ],
            )?;
            Some(map)
        }
        Some(_) => {
            return Err(ControlError::InvalidParams {
                tool: tool.into(),
                message: "`status_bar` must be a JSON object or null".into(),
            });
        }
    };

    Ok(StatusBarSettingsUpdate {
        visible: merge_status_bar_bool(
            tool,
            "status_bar_visible",
            "visible",
            optional_bool(tool, args, "status_bar_visible")?,
            nested_map,
        )?,
        show_context_window: merge_status_bar_bool(
            tool,
            "status_bar_show_context_window",
            "show_context_window",
            optional_bool(tool, args, "status_bar_show_context_window")?,
            nested_map,
        )?,
        show_5h_quota: merge_status_bar_bool(
            tool,
            "status_bar_show_5h_quota",
            "show_5h_quota",
            optional_bool(tool, args, "status_bar_show_5h_quota")?,
            nested_map,
        )?,
        show_7d_quota: merge_status_bar_bool(
            tool,
            "status_bar_show_7d_quota",
            "show_7d_quota",
            optional_bool(tool, args, "status_bar_show_7d_quota")?,
            nested_map,
        )?,
        show_pace: merge_status_bar_bool(
            tool,
            "status_bar_show_pace",
            "show_pace",
            optional_bool(tool, args, "status_bar_show_pace")?,
            nested_map,
        )?,
        show_subagents: merge_status_bar_bool(
            tool,
            "status_bar_show_subagents",
            "show_subagents",
            optional_bool(tool, args, "status_bar_show_subagents")?,
            nested_map,
        )?,
        show_folder: merge_status_bar_bool(
            tool,
            "status_bar_show_folder",
            "show_folder",
            optional_bool(tool, args, "status_bar_show_folder")?,
            nested_map,
        )?,
        show_audit_button: merge_status_bar_bool(
            tool,
            "status_bar_show_audit_button",
            "show_audit_button",
            optional_bool(tool, args, "status_bar_show_audit_button")?,
            nested_map,
        )?,
        show_system_summary: merge_status_bar_bool(
            tool,
            "status_bar_show_system_summary",
            "show_system_summary",
            optional_bool(tool, args, "status_bar_show_system_summary")?,
            nested_map,
        )?,
    })
}

/// Validates that an optional JSON numeric field in `map` is finite and strictly within `[min, max]` without silent clamping (`PROG-064`).
fn validate_optional_numeric_range(
    tool: &str,
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    min: f64,
    max: f64,
) -> Result<(), ControlError> {
    let Some(val) = map.get(key) else {
        return Ok(());
    };
    if matches!(val, JsonValue::Null) {
        return Ok(());
    }
    let numeric = match val {
        JsonValue::Integer(n) => *n as f64,
        JsonValue::Float(f) if f.is_finite() => *f,
        _ => {
            return Err(ControlError::InvalidParams {
                tool: tool.into(),
                message: format!("`terminal.{key}` must be a number in {min}..={max} or null"),
            });
        }
    };
    if !numeric.is_finite() || numeric < min || numeric > max {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("`terminal.{key}` must be within {min}..={max}, got `{numeric}`"),
        });
    }
    Ok(())
}

/// Strictly parses a nested `terminal` JSON patch for MCP `update_settings` and CLI `--terminal-json` (`PROG-064`, `RULE-027`).
///
/// Rejects unknown keys (including inside `font_features` object items), out-of-range numeric values
/// without silent clamping, and malformed `#RRGGBB` / enum strings before any mutation occurs.
pub fn parse_terminal_settings_update_strict(
    tool: &str,
    map: &BTreeMap<String, JsonValue>,
) -> Result<TerminalSettingsUpdate, ControlError> {
    validate_optional_numeric_range(
        tool,
        map,
        "font_size_px",
        f64::from(MIN_TERMINAL_FONT_SIZE_PX),
        f64::from(MAX_TERMINAL_FONT_SIZE_PX),
    )?;
    validate_optional_numeric_range(
        tool,
        map,
        "line_height_percent",
        f64::from(MIN_TERMINAL_LINE_HEIGHT_PERCENT),
        f64::from(MAX_TERMINAL_LINE_HEIGHT_PERCENT),
    )?;
    validate_optional_numeric_range(
        tool,
        map,
        "cell_height_adjust_px",
        f64::from(crate::terminal_settings::MIN_CELL_HEIGHT_ADJUST_PX),
        f64::from(crate::terminal_settings::MAX_CELL_HEIGHT_ADJUST_PX),
    )?;
    validate_optional_numeric_range(
        tool,
        map,
        "minimum_contrast_tenths",
        f64::from(MIN_MINIMUM_CONTRAST_TENTHS),
        f64::from(MAX_MINIMUM_CONTRAST_TENTHS),
    )?;
    validate_optional_numeric_range(
        tool,
        map,
        "cursor_opacity_percent",
        f64::from(MIN_CURSOR_OPACITY_PERCENT),
        f64::from(MAX_CURSOR_OPACITY_PERCENT),
    )?;
    validate_optional_numeric_range(
        tool,
        map,
        "padding_x_px",
        f64::from(MIN_TERMINAL_PADDING_PX),
        f64::from(MAX_TERMINAL_PADDING_PX),
    )?;
    validate_optional_numeric_range(
        tool,
        map,
        "padding_y_px",
        f64::from(MIN_TERMINAL_PADDING_PX),
        f64::from(MAX_TERMINAL_PADDING_PX),
    )?;
    validate_optional_numeric_range(
        tool,
        map,
        "scrollback_limit_bytes",
        0.0,
        MAX_SCROLLBACK_LIMIT_BYTES as f64,
    )?;
    validate_optional_numeric_range(
        tool,
        map,
        "mouse_scroll_multiplier",
        f64::from(MIN_MOUSE_SCROLL_MULTIPLIER),
        f64::from(MAX_MOUSE_SCROLL_MULTIPLIER),
    )?;

    if let Some(JsonValue::Array(items)) = map.get("font_features") {
        for item in items {
            if let JsonValue::Object(item_map) = item {
                reject_unknown_keys(tool, item_map, &["tag", "value"])?;
            }
        }
    }

    parse_terminal_settings_update_json_map(map, true).map_err(|err| ControlError::InvalidParams {
        tool: tool.into(),
        message: err.to_string(),
    })
}

/// Serializes only present fields of a `TerminalSettingsUpdate` for wire proxying over `control.sock`.
fn terminal_settings_update_to_json_map(
    update: &TerminalSettingsUpdate,
) -> BTreeMap<String, JsonValue> {
    let mut obj = BTreeMap::new();
    if let Some(ref family) = update.font_family {
        obj.insert("font_family".into(), JsonValue::String(family.clone()));
    }
    if let Some(size_px) = update.font_size_px {
        obj.insert(
            "font_size_px".into(),
            JsonValue::Integer(i64::from(size_px)),
        );
    }
    if let Some(line_height) = update.line_height_percent {
        obj.insert(
            "line_height_percent".into(),
            JsonValue::Integer(i64::from(line_height)),
        );
    }
    if let Some(adjust_px) = update.cell_height_adjust_px {
        obj.insert(
            "cell_height_adjust_px".into(),
            JsonValue::Integer(i64::from(adjust_px)),
        );
    }
    if let Some(ligatures) = update.font_ligatures {
        obj.insert("font_ligatures".into(), JsonValue::Bool(ligatures));
    }
    if let Some(ref features) = update.font_features {
        obj.insert(
            "font_features".into(),
            JsonValue::Array(
                features
                    .iter()
                    .map(|(tag, value)| JsonValue::String(format!("{tag}={value}")))
                    .collect(),
            ),
        );
    }
    if let Some(preset) = update.ansi_palette_preset {
        obj.insert(
            "ansi_palette_preset".into(),
            JsonValue::String(preset.slug().into()),
        );
    }
    let has_ansi_overrides = update.ansi_palette_overrides.iter().any(Option::is_some);
    let has_extended_overrides = !update.extended_palette_overrides.is_empty();
    let has_slot_overrides = has_ansi_overrides || has_extended_overrides;
    if update.clear_ansi_palette_overrides {
        if has_extended_overrides {
            let mut full = BTreeMap::new();
            for (idx, slot) in update.ansi_palette_overrides.iter().enumerate() {
                let value = match slot {
                    Some(Some(rgb)) => JsonValue::String(format_hex_rgb_color(*rgb)),
                    _ => JsonValue::Null,
                };
                full.insert(idx.to_string(), value);
            }
            for (&idx, &color_opt) in &update.extended_palette_overrides {
                full.insert(
                    idx.to_string(),
                    color_opt.map_or(JsonValue::Null, |rgb| {
                        JsonValue::String(format_hex_rgb_color(rgb))
                    }),
                );
            }
            obj.insert("ansi_palette_overrides".into(), JsonValue::Object(full));
        } else if has_ansi_overrides {
            let mut items = Vec::with_capacity(ANSI_PALETTE_LEN);
            for slot in &update.ansi_palette_overrides {
                match slot {
                    Some(Some(rgb)) => items.push(JsonValue::String(format_hex_rgb_color(*rgb))),
                    _ => items.push(JsonValue::Null),
                }
            }
            obj.insert("ansi_palette_overrides".into(), JsonValue::Array(items));
        } else {
            obj.insert("ansi_palette_overrides".into(), JsonValue::Null);
        }
    } else if has_slot_overrides {
        let mut sparse = BTreeMap::new();
        for (idx, slot) in update.ansi_palette_overrides.iter().enumerate() {
            if let Some(color_opt) = slot {
                sparse.insert(
                    idx.to_string(),
                    match color_opt {
                        Some(rgb) => JsonValue::String(format_hex_rgb_color(*rgb)),
                        None => JsonValue::Null,
                    },
                );
            }
        }
        for (&idx, &color_opt) in &update.extended_palette_overrides {
            sparse.insert(
                idx.to_string(),
                color_opt.map_or(JsonValue::Null, |rgb| {
                    JsonValue::String(format_hex_rgb_color(rgb))
                }),
            );
        }
        obj.insert("ansi_palette_overrides".into(), JsonValue::Object(sparse));
    }
    if let Some(bg) = update.background_color {
        obj.insert(
            "background_color".into(),
            bg.map_or(JsonValue::Null, |rgb| {
                JsonValue::String(format_hex_rgb_color(rgb))
            }),
        );
    }
    if let Some(fg) = update.foreground_color {
        obj.insert(
            "foreground_color".into(),
            fg.map_or(JsonValue::Null, |rgb| {
                JsonValue::String(format_hex_rgb_color(rgb))
            }),
        );
    }
    if let Some(sel_bg) = update.selection_background {
        obj.insert(
            "selection_background".into(),
            sel_bg.map_or(JsonValue::Null, |rgb| {
                JsonValue::String(format_hex_rgb_color(rgb))
            }),
        );
    }
    if let Some(sel_fg) = update.selection_foreground {
        obj.insert(
            "selection_foreground".into(),
            sel_fg.map_or(JsonValue::Null, |rgb| {
                JsonValue::String(format_hex_rgb_color(rgb))
            }),
        );
    }
    if let Some(bold_is_bright) = update.bold_is_bright {
        obj.insert("bold_is_bright".into(), JsonValue::Bool(bold_is_bright));
    }
    if let Some(contrast) = update.minimum_contrast_tenths {
        obj.insert(
            "minimum_contrast_tenths".into(),
            JsonValue::Integer(i64::from(contrast)),
        );
    }
    if let Some(style) = update.cursor_style {
        obj.insert(
            "cursor_style".into(),
            JsonValue::String(style.slug().into()),
        );
    }
    if let Some(blink) = update.cursor_blink {
        obj.insert(
            "cursor_blink".into(),
            blink.map_or(JsonValue::Null, JsonValue::Bool),
        );
    }
    if let Some(opacity) = update.cursor_opacity_percent {
        obj.insert(
            "cursor_opacity_percent".into(),
            JsonValue::Integer(i64::from(opacity)),
        );
    }
    if let Some(color) = update.cursor_color {
        obj.insert(
            "cursor_color".into(),
            color.map_or(JsonValue::Null, |rgb| {
                JsonValue::String(format_hex_rgb_color(rgb))
            }),
        );
    }
    if let Some(text_color) = update.cursor_text_color {
        obj.insert(
            "cursor_text_color".into(),
            text_color.map_or(JsonValue::Null, |rgb| {
                JsonValue::String(format_hex_rgb_color(rgb))
            }),
        );
    }
    if let Some(px) = update.padding_x_px {
        obj.insert("padding_x_px".into(), JsonValue::Integer(i64::from(px)));
    }
    if let Some(py) = update.padding_y_px {
        obj.insert("padding_y_px".into(), JsonValue::Integer(i64::from(py)));
    }
    if let Some(scrollback) = update.scrollback_limit_bytes {
        obj.insert(
            "scrollback_limit_bytes".into(),
            JsonValue::Integer(i64::try_from(scrollback).unwrap_or(i64::MAX)),
        );
    }
    if let Some(mult) = update.mouse_scroll_multiplier {
        obj.insert(
            "mouse_scroll_multiplier".into(),
            JsonValue::Integer(i64::from(mult)),
        );
    }
    if let Some(copy_on_select) = update.copy_on_select {
        obj.insert("copy_on_select".into(), JsonValue::Bool(copy_on_select));
    }
    if let Some(option_as_alt) = update.macos_option_as_alt {
        obj.insert("macos_option_as_alt".into(), JsonValue::Bool(option_as_alt));
    }
    if let Some(hide_mouse) = update.mouse_hide_while_typing {
        obj.insert(
            "mouse_hide_while_typing".into(),
            JsonValue::Bool(hide_mouse),
        );
    }
    if let Some(policy) = update.clipboard_write_policy {
        obj.insert(
            "clipboard_write_policy".into(),
            JsonValue::String(policy.slug().into()),
        );
    }
    if let Some(protect) = update.clipboard_paste_protection {
        obj.insert(
            "clipboard_paste_protection".into(),
            JsonValue::Bool(protect),
        );
    }
    if let Some(predict) = update.predictive_echo {
        obj.insert("predictive_echo".into(), JsonValue::Bool(predict));
    }
    obj
}

/// Extracts an optional array-of-strings field `key` (`None`/`null` -> empty `Vec`), failing if any element is not a string.
fn optional_string_array(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Vec<String>, ControlError> {
    match args.get(key) {
        None | Some(JsonValue::Null) => Ok(Vec::new()),
        Some(JsonValue::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(text) = item.as_str() else {
                    return Err(ControlError::InvalidParams {
                        tool: tool.into(),
                        message: format!("every entry in `{key}` must be a string"),
                    });
                };
                out.push(text.to_string());
            }
            Ok(out)
        }
        Some(_) => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` must be an array of strings"),
        }),
    }
}

/// Extracts a required unsigned 32-bit integer field `key`, returning `InvalidParams` if absent, negative, or above `u32::MAX`.
fn require_u32(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<u32, ControlError> {
    let Some(raw) = args.get(key).and_then(JsonValue::as_u64) else {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("missing required unsigned integer field `{key}`"),
        });
    };
    u32::try_from(raw).map_err(|_| ControlError::InvalidParams {
        tool: tool.into(),
        message: format!("field `{key}` exceeds u32 range"),
    })
}

/// Extracts a required `session_id` accepting a positive integer or `"session-<n>"` / `"<n>"` string.
fn require_session_id(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
) -> Result<SessionId, ControlError> {
    let Some(value) = args.get("session_id") else {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: "missing required field `session_id`".into(),
        });
    };
    parse_session_id_json_value(tool, value)
}

/// Extracts an optional `session_id` (`None`/`null` -> `Ok(None)`), failing on invalid non-null values.
fn optional_session_id(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
) -> Result<Option<SessionId>, ControlError> {
    match args.get("session_id") {
        None | Some(JsonValue::Null) => Ok(None),
        Some(value) => parse_session_id_json_value(tool, value).map(Some),
    }
}

/// Parses a string session identifier (`"<n>"` or `"session-<n>"`, ASCII digits only, `>= 1`) into a `SessionId` (`RULE-027`).
pub fn parse_session_id_str(tool: &str, raw: &str) -> Result<SessionId, ControlError> {
    let trimmed = raw.trim();
    let numeric = trimmed.strip_prefix("session-").unwrap_or(trimmed);
    let parsed = if !numeric.is_empty() && numeric.bytes().all(|byte| byte.is_ascii_digit()) {
        numeric.parse::<u64>().ok().filter(|id| *id > 0)
    } else {
        None
    };
    let Some(raw_id) = parsed else {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: "`session_id` must be a positive integer or `session-<n>`".into(),
        });
    };
    Ok(SessionId::new(raw_id))
}

/// Parses a JSON integer or `"session-<n>"` / `"<n>"` string into a validated `SessionId`.
fn parse_session_id_json_value(tool: &str, value: &JsonValue) -> Result<SessionId, ControlError> {
    match value {
        JsonValue::Integer(num) if *num > 0 => {
            u64::try_from(*num)
                .map(SessionId::new)
                .map_err(|_| ControlError::InvalidParams {
                    tool: tool.into(),
                    message: "`session_id` must be a positive integer or `session-<n>`".into(),
                })
        }
        JsonValue::String(raw) => parse_session_id_str(tool, raw),
        _ => Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: "`session_id` must be a positive integer or `session-<n>`".into(),
        }),
    }
}

/// Parses a 1-based positive integer index string (`1..=i64::MAX`, ASCII digits only) (`RULE-027`).
pub fn parse_one_based_index_str(tool: &str, raw: &str) -> Result<usize, ControlError> {
    let trimmed = raw.trim();
    let parsed_i64 = if !trimmed.is_empty() && trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        trimmed.parse::<i64>().ok().filter(|idx| *idx >= 1)
    } else {
        None
    };
    let Some(valid_i64) = parsed_i64 else {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!(
                "expected 1-based positive integer <= {}, got `{raw}`",
                i64::MAX
            ),
        });
    };
    usize::try_from(valid_i64).map_err(|_| ControlError::InvalidParams {
        tool: tool.into(),
        message: "index exceeds platform range".into(),
    })
}

/// Extracts a required 1-based positive integer index field `key` (`1..=i64::MAX`).
fn require_one_based_index(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<usize, ControlError> {
    let Some(raw) = args.get(key).and_then(JsonValue::as_i64) else {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` must be a positive integer >= 1"),
        });
    };
    if raw < 1 {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("field `{key}` must be >= 1"),
        });
    }
    usize::try_from(raw).map_err(|_| ControlError::InvalidParams {
        tool: tool.into(),
        message: format!("field `{key}` exceeds index range"),
    })
}

/// Parses a `list_sessions` status filter string (`running`, `needs_attention`, `stopped`, or `error`), normalizing hyphens (`RULE-027`).
pub fn parse_session_status(raw: &str) -> Result<SessionStatus, ControlError> {
    match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "running" => Ok(SessionStatus::Running),
        "needs_attention" => Ok(SessionStatus::NeedsAttention),
        "stopped" => Ok(SessionStatus::Stopped),
        "error" => Ok(SessionStatus::Error),
        _ => Err(ControlError::InvalidParams {
            tool: "list_sessions".into(),
            message: format!(
                "unknown status `{raw}` (expected running, needs_attention, stopped, or error)"
            ),
        }),
    }
}

/// Parses a `set_session_status` indicator string (`none` or `recording`) (`RULE-027`).
pub fn parse_session_indicator(raw: &str) -> Result<SessionIndicator, ControlError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" => Ok(SessionIndicator::None),
        "recording" => Ok(SessionIndicator::Recording),
        _ => Err(ControlError::InvalidParams {
            tool: "set_session_status".into(),
            message: format!("unknown indicator `{raw}` (expected none or recording)"),
        }),
    }
}

/// Parses a `list_tickets` state filter string (`frontier`, `active`, `blocked`, or `closed`) (`RULE-027`).
pub fn parse_ticket_state(raw: &str) -> Result<TicketState, ControlError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "frontier" => Ok(TicketState::Frontier),
        "active" => Ok(TicketState::Active),
        "blocked" => Ok(TicketState::Blocked),
        "closed" => Ok(TicketState::Closed),
        _ => Err(ControlError::InvalidParams {
            tool: "list_tickets".into(),
            message: format!(
                "unknown ticket state `{raw}` (expected frontier, active, blocked, or closed)"
            ),
        }),
    }
}

/// Converts a `SessionId` into a JSON integer (falling back to `"session-N"` if above `i64::MAX`).
pub fn session_id_to_json(session_id: SessionId) -> JsonValue {
    match i64::try_from(session_id.raw()) {
        Ok(int_val) => JsonValue::Integer(int_val),
        Err(_) => JsonValue::String(session_id.to_string()),
    }
}

/// Wire identifier for an `ArtifactKind` returned in MCP JSON payloads.
pub const fn artifact_kind_wire_name(kind: ArtifactKind) -> &'static str {
    match kind {
        ArtifactKind::LiveUrl => "live_url",
        ArtifactKind::LocalHtmlFile => "local_html_file",
        ArtifactKind::LocalHtmlDirectory => "local_html_directory",
        ArtifactKind::WasmModuleDirectory => "wasm_module_directory",
    }
}

/// Shared layout application helper used by both `CockpitShell` and `SimControlServer` (`RULE-027`).
///
/// Validates non-hideable panel overrides before applying any preset changes (`PROG-064`).
pub fn apply_layout_to_runtime<S: SessionBackend, T: TerminalBackend>(
    runtime: &mut CockpitRuntime<S, T>,
    preset: Option<LayoutPreset>,
    sidebar: Option<bool>,
    buddies_sliver: Option<bool>,
    tickets: Option<bool>,
    artifact: Option<bool>,
) -> Result<JsonValue, ControlError> {
    if let Some(visible) = sidebar {
        runtime.set_panel_visible(PanelSlot::Sidebar, visible)?;
    }
    if let Some(layout_preset) = preset {
        let (preset_sidebar, preset_buddies, preset_tickets, preset_artifact) =
            layout_preset.panel_visibility();
        runtime.set_panel_visible(PanelSlot::Sidebar, preset_sidebar)?;
        runtime.set_panel_visible(PanelSlot::BuddiesSliver, preset_buddies)?;
        runtime.set_panel_visible(PanelSlot::Tickets, preset_tickets)?;
        runtime.set_panel_visible(PanelSlot::Artifact, preset_artifact)?;
        runtime.set_panel_visible(PanelSlot::Transcripts, false)?;
    }
    if let Some(visible) = buddies_sliver {
        runtime.set_panel_visible(PanelSlot::BuddiesSliver, visible)?;
    }
    if let Some(visible) = tickets {
        runtime.set_panel_visible(PanelSlot::Tickets, visible)?;
    }
    if let Some(visible) = artifact {
        runtime.set_panel_visible(PanelSlot::Artifact, visible)?;
    }

    Ok(serialize_layout_payload(runtime.controller()))
}

/// Derives the active named `LayoutPreset` from current panel visibilities, or `None` when custom.
pub fn detect_layout_preset(controller: &CockpitController) -> Option<LayoutPreset> {
    if controller.is_panel_visible(PanelSlot::Transcripts) {
        return None;
    }
    let current = (
        controller.is_panel_visible(PanelSlot::Sidebar),
        controller.is_panel_visible(PanelSlot::BuddiesSliver),
        controller.is_panel_visible(PanelSlot::Tickets),
        controller.is_panel_visible(PanelSlot::Artifact),
    );
    if current == LayoutPreset::Default.panel_visibility() {
        Some(LayoutPreset::Default)
    } else if current == LayoutPreset::Focus.panel_visibility() {
        Some(LayoutPreset::Focus)
    } else if current == LayoutPreset::Review.panel_visibility() {
        Some(LayoutPreset::Review)
    } else {
        None
    }
}

/// Wire identifier for a `RightDrawerTab` (`"tickets"`, `"artifact"`, or `"transcripts"`).
const fn right_drawer_tab_wire_name(tab: RightDrawerTab) -> &'static str {
    match tab {
        RightDrawerTab::Tickets => "tickets",
        RightDrawerTab::Artifact => "artifact",
        RightDrawerTab::Transcripts => "transcripts",
    }
}

/// Shared serializer for cockpit layout visibility and preset metadata (`RULE-027`).
pub fn serialize_layout_payload(controller: &CockpitController) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert(
        "preset".into(),
        JsonValue::String(
            detect_layout_preset(controller)
                .map_or("custom", LayoutPreset::as_str)
                .into(),
        ),
    );
    out.insert(
        "sidebar".into(),
        JsonValue::Bool(controller.is_panel_visible(PanelSlot::Sidebar)),
    );
    out.insert(
        "buddies_sliver".into(),
        JsonValue::Bool(controller.is_panel_visible(PanelSlot::BuddiesSliver)),
    );
    out.insert(
        "terminal".into(),
        JsonValue::Bool(controller.is_panel_visible(PanelSlot::Terminal)),
    );
    out.insert(
        "tickets".into(),
        JsonValue::Bool(controller.is_panel_visible(PanelSlot::Tickets)),
    );
    out.insert(
        "artifact".into(),
        JsonValue::Bool(controller.is_panel_visible(PanelSlot::Artifact)),
    );
    out.insert(
        "transcripts".into(),
        JsonValue::Bool(controller.is_panel_visible(PanelSlot::Transcripts)),
    );
    out.insert(
        "right_drawer_tab".into(),
        match controller.active_right_drawer_tab() {
            Some(tab) => JsonValue::String(right_drawer_tab_wire_name(tab).into()),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "last_right_drawer_tab".into(),
        JsonValue::String(right_drawer_tab_wire_name(controller.last_right_drawer_tab()).into()),
    );
    JsonValue::Object(out)
}

/// Pure-Rust snapshot of the active Artifact / WASM Panel state serialized in `get_state`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArtifactStateSnapshot {
    /// Whether an active Artifact (URL, local HTML, or WASM) is currently loaded.
    pub open: bool,
    /// Whether the right-drawer Artifacts tab is currently visible.
    pub panel_visible: bool,
    /// Classification of the active Artifact, if any.
    pub kind: Option<ArtifactKind>,
    /// Display title of the active Artifact (custom title override or derived label), if any.
    pub title: Option<String>,
    /// Active URL currently loaded in `WKWebView` (remote or loopback), if any.
    pub url: Option<String>,
    /// Canonical root directory path for local/WASM Artifacts, if any.
    pub root_dir: Option<String>,
    /// Relative entry filename (such as `index.html`) for local/WASM Artifacts, if any.
    pub entry_relative_path: Option<String>,
    /// Monotonic hot-reload revision for local/WASM Artifacts, if any.
    pub revision: Option<u64>,
    /// Registered WASM Panel identifier currently loaded in the Artifact host, if any.
    pub active_wasm_panel_id: Option<String>,
    /// Latest user-visible Artifact error banner message, if any.
    pub error: Option<String>,
    /// Number of discovered chat artifacts tracked for the currently active Session.
    pub active_session_discovered_count: usize,
    /// Total number of discovered chat artifacts across all open Sessions.
    pub total_discovered_count: usize,
    /// Discovered chat artifacts across all open Sessions ordered newest-first.
    pub discovered: Vec<DiscoveredArtifact>,
}

/// Pure-Rust snapshot of the Enter-to-go Ticket Dispatch launcher state serialized in `get_state` and launcher commands.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DispatchLauncherSnapshot {
    /// Whether the Dispatch launcher is currently open.
    pub open: bool,
    /// Canonical Ticket ID loaded into the launcher, if open.
    pub ticket_id: Option<TicketId>,
    /// Human-readable title of the Ticket loaded into the launcher, if open.
    pub ticket_title: Option<String>,
    /// Currently selected target Host ID, if open.
    pub host_id: Option<HostId>,
    /// Currently selected coding-agent CLI command, if open.
    pub agent: Option<String>,
    /// Resolved repository checkout root path for the selected Host, if known.
    pub repo_root: Option<String>,
    /// Previewed git branch name (`owo/<n>-<slug>`), if preview succeeded.
    pub branch: Option<String>,
    /// Previewed git worktree path, if preview succeeded.
    pub worktree_path: Option<String>,
    /// Preview validation error blocking launch (for example missing `[repos]` path), if any.
    pub preview_error: Option<String>,
    /// `true` while background worktree creation is currently in flight.
    pub launching: bool,
    /// Latest runtime launch error displayed inside the launcher, if any.
    pub error: Option<String>,
}

/// Pure-Rust snapshot of the Tickets Panel state serialized in `get_state` and `set_ticket_filter`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketsStateSnapshot {
    /// Active Tickets Panel filter (`all`, `current-repo`, `frontier`, `active`, or `blocked`).
    pub filter: TicketFilter,
    /// Repository resolved for the active Session (used by `current-repo`), if any.
    pub current_repo: Option<RepoSlug>,
    /// Deduplicated watched and discovered repository slugs.
    pub watched_repos: Vec<RepoSlug>,
    /// Derived loading indicator while a sync, auto-fetch, or active-Session repo probe is running.
    pub loading: bool,
    /// `true` while a full `refresh_tickets` sweep is in flight.
    pub refresh_in_flight: bool,
    /// Current Ticket sync lifecycle phase (`Idle`, `DiscoveringRepos`, `SyncingRepos`, or `SyncingRepo`).
    pub sync_phase: TicketSyncPhase,
    /// Number of repositories completed in the active sync sweep (`0` when idle or discovering).
    pub sync_completed: usize,
    /// Total number of repositories or discovery targets in the active sync sweep (`0` when idle).
    pub sync_total: usize,
    /// Repository currently being fetched during a sync sweep or single-repo refresh, if any.
    pub syncing_repo: Option<RepoSlug>,
    /// Monotonic millisecond timestamp of the most recent completed Ticket sync, if any.
    pub last_synced_at_ms: Option<u64>,
    /// Persistent config parse error from `~/.config/owo/mux.toml`, if any.
    pub config_error: Option<String>,
    /// Transient error from `gh` sync or claim operations, if any.
    pub status_error: Option<String>,
    /// Visible open Tickets matching `filter` in panel order (Frontier, Active, Blocked).
    pub visible_tickets: Vec<Ticket>,
    /// Number of visible Frontier Tickets under `filter`.
    pub frontier_count: usize,
    /// Number of visible Active Tickets under `filter`.
    pub active_count: usize,
    /// Number of visible Blocked Tickets under `filter`.
    pub blocked_count: usize,
    /// Current state of the Enter-to-go Dispatch launcher.
    pub dispatch_launcher: DispatchLauncherSnapshot,
}

/// Pure-Rust snapshot of all live `AppSettings` and ambient bar preferences serialized by `get_settings`, `update_settings`, and `get_state`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsStateSnapshot {
    /// Active cockpit Theme Preset (fallback when `custom_palette_id` is `None`).
    pub theme_preset: ThemePreset,
    /// Active saved custom palette ID when a custom palette is selected, or `None`.
    pub custom_palette_id: Option<String>,
    /// Optional explicit Needs-Attention `0xRRGGBB` override (`None` = active palette default).
    pub attention_color: Option<u32>,
    /// Effective resolved `status_attention` RGB color (`attention_color` or active preset default).
    pub effective_attention_color: u32,
    /// Active workspace-wide Buddy Icon Pack.
    pub icon_pack: IconPackId,
    /// Active workspace-wide saved custom Buddy character ID applied across Sessions, or `None`.
    pub active_custom_buddy_id: Option<String>,
    /// Whether inline Sidebar Buddy sprites are currently visible.
    pub show_inline_buddies: bool,
    /// Persisted preferred Left Sessions Sidebar mode (`Expanded` or `Condensed`).
    pub default_sidebar_mode: DefaultSidebarMode,
    /// Active terminal monospace font size in logical pixels (`9..=28`).
    pub terminal_font_size_px: u8,
    /// Full Ghostty-compatible terminal typography, color scheme, cursor, layout, and input settings.
    pub terminal: TerminalSettings,
    /// Whether the top-middle ambient visualization bar is currently visible.
    pub ambient_visible: bool,
    /// Currently selected built-in slow ambient visualization preset.
    pub ambient_preset: AmbientPreset,
    /// Active saved custom ambient slug when a custom procedural ambient is selected, or `None`.
    pub custom_ambient_id: Option<String>,
    /// Whether supported coding agents launch with skip-permissions flags enabled (off by default).
    pub dangerously_skip_permissions: bool,
    /// Whether interactive UI close triggers prompt for confirmation before closing a Session (on by default).
    pub confirm_close_session: bool,
    /// Whether OwO Mux's macOS Keep Alive ("caffeine") assertion is enabled (on by default).
    pub keep_alive_enabled: bool,
    /// Whether developer Debug Mode is currently enabled (off by default, zero overhead when disabled).
    pub debug_mode: bool,
    /// Toast overlay and macOS Bell notification preferences.
    pub notifications: NotificationSettings,
    /// Bottom Status Bar visibility and per-segment toggle preferences.
    pub status_bar: StatusBarSettings,
    /// Count of live Sessions carrying a per-Session Buddy sprite override.
    pub session_override_count: usize,
    /// `OwO Speak` Dictation Context Tile mode.
    pub speak_tab_mode: SpeakTabMode,
    /// Whether the `OwO Control` Context Tile is hidden.
    pub control_tile_hidden: bool,
    /// Active workspace-wide local Buddy pack ID, or `None`.
    pub active_local_pack_id: Option<String>,
    /// First-party add-ons detected as installed.
    pub installed_addons: Vec<OwOAddonId>,
}

impl Default for SettingsStateSnapshot {
    fn default() -> Self {
        let defaults = AppSettings::default();
        let colors = ThemeColors::resolve(defaults.theme_preset, defaults.attention_color);
        Self {
            theme_preset: defaults.theme_preset,
            custom_palette_id: None,
            attention_color: defaults.attention_color,
            effective_attention_color: colors.status_attention,
            icon_pack: defaults.icon_pack,
            active_custom_buddy_id: None,
            show_inline_buddies: defaults.show_inline_buddies,
            default_sidebar_mode: defaults.default_sidebar_mode,
            terminal_font_size_px: defaults.terminal.font_size_px,
            terminal: defaults.terminal,
            ambient_visible: false,
            ambient_preset: AmbientPreset::default(),
            custom_ambient_id: None,
            dangerously_skip_permissions: defaults.dangerously_skip_permissions,
            confirm_close_session: defaults.confirm_close_session,
            keep_alive_enabled: defaults.keep_alive_enabled,
            debug_mode: defaults.debug_mode,
            notifications: defaults.notifications,
            status_bar: defaults.status_bar,
            session_override_count: 0,
            speak_tab_mode: defaults.speak_tab_mode,
            control_tile_hidden: defaults.control_tile_hidden,
            active_local_pack_id: None,
            installed_addons: Vec::new(),
        }
    }
}

/// Live snapshot of cockpit UI overlays, modals, Sidebar mode, and right-drawer tab serialized in `get_state` and `navigate_ui`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UiStateSnapshot {
    /// Whether the active Session is the `mux` webview Session (OwO Mux Settings).
    pub settings_open: bool,
    /// Tab named by that Session's route (`Appearance` when it has none), or `None` when closed.
    pub settings_tab: Option<SettingsTab>,
    /// Whether the 4-column Tickets Kanban board zoom modal is open/visible.
    pub kanban_open: bool,
    /// Canonical Ticket ID displayed inside the Ticket Detail zoom modal, if open.
    pub ticket_detail_id: Option<TicketId>,
    /// Whether the Cmd+K Command Palette modal is currently open.
    pub command_palette_open: bool,
    /// Whether the floating Buddy Character Picker popover is currently open.
    pub icon_picker_open: bool,
    /// Whether the floating Ambient Style Picker popover is currently open.
    pub ambient_picker_open: bool,
    /// Whether the built-in `owo-mux://system-monitor` WebView Session is currently active.
    pub system_monitor_open: bool,
    /// Whether the Cmd+Shift+S Session Tracker built-in WebView Session is currently active.
    pub session_tracker_open: bool,
    /// Canonical Ticket ID displayed inside the open runbook step-progress popover, if any.
    pub runbook_popover_ticket_id: Option<TicketId>,
    /// Whether the Minecraft F3-style live Debug HUD overlay is currently open.
    pub debug_hud_open: bool,
    /// Current live 2-state Left Sessions Sidebar display mode (`Expanded` or `Condensed`).
    pub sidebar_mode: SidebarMode,
    /// Currently visible right-drawer tab (`Tickets` or `Artifact`), or `None` when collapsed.
    pub right_tab: Option<RightDrawerTab>,
}

/// Live macOS `CGWindowID` metadata serialized under `windows` in `get_state` and `navigate_ui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WindowsStateSnapshot {
    /// CoreGraphics `CGWindowID` (`NSWindow.windowNumber`) for the main `CockpitShell` window, if available.
    pub main_window_id: Option<u32>,
    /// The main window's `CGWindowID` while Settings (the `mux` webview Session) is open, else `None`.
    pub settings_window_id: Option<u32>,
}

/// IDs of every `mux` webview Session (the Sessions that host OwO Mux Settings).
pub fn mux_settings_session_ids(controller: &CockpitController) -> Vec<SessionId> {
    controller
        .sessions()
        .iter()
        .filter(|session| {
            session
                .webview
                .as_ref()
                .is_some_and(|target| target.surface == OwOUiSurface::Mux)
        })
        .map(|session| session.id)
        .collect()
}

/// Plans `ui settings open [tab]`: the `mux` target to focus or create, and the stale `mux` Sessions to close first.
///
/// No `tab` refocuses any open `mux` Session; a `tab` opens route `#/<tab>` and closes `mux` Sessions on other routes.
pub fn plan_mux_settings_open(
    controller: &CockpitController,
    tab: Option<SettingsTab>,
) -> (OwOUiWebViewTarget, Vec<SessionId>) {
    let open_targets = controller
        .sessions()
        .iter()
        .filter_map(|session| Some((session.id, session.webview.as_ref()?)))
        .filter(|(_, target)| target.surface == OwOUiSurface::Mux);
    match tab {
        None => {
            let target = open_targets
                .map(|(_, target)| target.clone())
                .next()
                .unwrap_or(OwOUiWebViewTarget {
                    surface: OwOUiSurface::Mux,
                    path: None,
                });
            (target, Vec::new())
        }
        Some(tab) => {
            let target = OwOUiWebViewTarget {
                surface: OwOUiSurface::Mux,
                path: Some(tab.slug().to_string()),
            };
            let stale = open_targets
                .filter(|(_, open)| **open != target)
                .map(|(id, _)| id)
                .collect();
            (target, stale)
        }
    }
}

/// Returns all open built-in `owo-mux://` WebView Session IDs matching `surface`.
pub fn built_in_surface_session_ids(
    controller: &CockpitController,
    surface: MuxBuiltInSurface,
) -> Vec<SessionId> {
    controller
        .sessions()
        .iter()
        .filter(|session| session.built_in_webview == Some(surface))
        .map(|session| session.id)
        .collect()
}

/// Returns `true` while the active Session is the built-in `owo-mux://` WebView Session for `surface`.
pub fn is_built_in_surface_active(
    controller: &CockpitController,
    surface: MuxBuiltInSurface,
) -> bool {
    controller
        .active_session_id()
        .and_then(|id| controller.session(id))
        .is_some_and(|session| session.built_in_webview == Some(surface))
}

/// Settings `(open, tab)` for `UiStateSnapshot`: open while the active Session is a `mux` webview Session.
pub fn mux_settings_ui_state(controller: &CockpitController) -> (bool, Option<SettingsTab>) {
    let active_target = controller
        .active_session_id()
        .and_then(|id| controller.session(id))
        .and_then(|session| session.webview.as_ref())
        .filter(|target| target.surface == OwOUiSurface::Mux);
    match active_target {
        Some(target) => (
            true,
            target
                .path
                .as_deref()
                .map_or(Some(SettingsTab::Appearance), |path| {
                    SettingsTab::parse(path).ok()
                }),
        ),
        None => (false, None),
    }
}

/// Shared serializer for `SettingsStateSnapshot` (`RULE-027`).
pub fn serialize_settings_state_payload(settings: &SettingsStateSnapshot) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert(
        "theme_preset".into(),
        JsonValue::String(
            settings
                .custom_palette_id
                .clone()
                .unwrap_or_else(|| settings.theme_preset.as_str().into()),
        ),
    );
    out.insert(
        "custom_palette_id".into(),
        match &settings.custom_palette_id {
            Some(id) => JsonValue::String(id.clone()),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "attention_color".into(),
        match settings.attention_color {
            Some(rgb) => JsonValue::String(format_hex_rgb_color(rgb)),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "effective_attention_color".into(),
        JsonValue::String(format_hex_rgb_color(settings.effective_attention_color)),
    );
    out.insert(
        "icon_pack".into(),
        JsonValue::String(settings.icon_pack.slug().into()),
    );
    out.insert(
        "active_custom_buddy_id".into(),
        match &settings.active_custom_buddy_id {
            Some(id) => JsonValue::String(id.clone()),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "show_inline_buddies".into(),
        JsonValue::Bool(settings.show_inline_buddies),
    );
    out.insert(
        "default_sidebar_mode".into(),
        JsonValue::String(settings.default_sidebar_mode.slug().into()),
    );
    out.insert(
        "terminal_font_size_px".into(),
        JsonValue::Integer(i64::from(clamp_terminal_font_size_px(
            settings.terminal_font_size_px,
        ))),
    );
    out.insert(
        "terminal".into(),
        JsonValue::Object(terminal_settings_to_json_map(&settings.terminal)),
    );
    out.insert(
        "ambient_visible".into(),
        JsonValue::Bool(settings.ambient_visible),
    );
    out.insert(
        "ambient_preset".into(),
        JsonValue::String(
            settings
                .custom_ambient_id
                .clone()
                .unwrap_or_else(|| settings.ambient_preset.slug().into()),
        ),
    );
    out.insert(
        "custom_ambient_id".into(),
        match &settings.custom_ambient_id {
            Some(id) => JsonValue::String(id.clone()),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "dangerously_skip_permissions".into(),
        JsonValue::Bool(settings.dangerously_skip_permissions),
    );
    out.insert(
        "confirm_close_session".into(),
        JsonValue::Bool(settings.confirm_close_session),
    );
    let base_colors = ThemeColors::resolve(settings.theme_preset, settings.attention_color);
    out.insert(
        "notifications".into(),
        serialize_notification_settings_snapshot(&settings.notifications, base_colors),
    );
    out.insert(
        "status_bar".into(),
        JsonValue::Object(status_bar_settings_to_json_map(&settings.status_bar)),
    );
    out.insert(
        "keep_alive_enabled".into(),
        JsonValue::Bool(settings.keep_alive_enabled),
    );
    out.insert("debug_mode".into(), JsonValue::Bool(settings.debug_mode));
    out.insert(
        "session_override_count".into(),
        usize_to_json(settings.session_override_count),
    );
    out.insert(
        "speak_tab_mode".into(),
        JsonValue::String(settings.speak_tab_mode.slug().into()),
    );
    out.insert(
        "control_tile_hidden".into(),
        JsonValue::Bool(settings.control_tile_hidden),
    );
    out.insert(
        "active_local_pack_id".into(),
        settings
            .active_local_pack_id
            .clone()
            .map_or(JsonValue::Null, JsonValue::String),
    );
    out.insert(
        "installed_addons".into(),
        JsonValue::Array(
            settings
                .installed_addons
                .iter()
                .map(|addon| JsonValue::String(addon.slug().into()))
                .collect(),
        ),
    );
    JsonValue::Object(out)
}

/// Serializes `NotificationSettings` alongside resolved effective `#RRGGBB` toast colors (`RULE-027`).
fn serialize_notification_settings_snapshot(
    notifications: &NotificationSettings,
    colors: ThemeColors,
) -> JsonValue {
    let mut out = notification_settings_to_json_map(notifications);
    let mut effective = BTreeMap::new();
    for kind in ToastKind::ALL {
        effective.insert(
            kind.as_str().to_string(),
            JsonValue::String(format_hex_rgb_color(resolve_toast_accent_color(
                notifications,
                kind,
                colors,
            ))),
        );
    }
    out.insert("effective_colors".into(), JsonValue::Object(effective));
    JsonValue::Object(out)
}

/// Shared serializer for `send_toast` MCP and CLI responses (`RULE-027`).
pub fn serialize_send_toast_payload(
    outcome: ToastPushOutcome,
    toast: Option<&Toast>,
    active_count: usize,
) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("shown".into(), JsonValue::Bool(outcome.shown));
    out.insert(
        "suppressed".into(),
        JsonValue::Bool(outcome.suppressed_toast),
    );
    out.insert("bell_played".into(), JsonValue::Bool(outcome.bell_played));
    out.insert(
        "toast".into(),
        match toast {
            Some(item) => serialize_toast_payload(item),
            None => JsonValue::Null,
        },
    );
    out.insert("active_count".into(), usize_to_json(active_count));
    JsonValue::Object(out)
}

/// Shared serializer for `dismiss_toasts` MCP and CLI responses (`RULE-027`).
pub fn serialize_dismiss_toasts_payload(dismissed: usize, remaining: usize) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("dismissed".into(), usize_to_json(dismissed));
    out.insert("remaining".into(), usize_to_json(remaining));
    JsonValue::Object(out)
}

/// Shared serializer for `UiStateSnapshot` (`RULE-027`).
pub fn serialize_ui_state_payload(ui: &UiStateSnapshot) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("settings_open".into(), JsonValue::Bool(ui.settings_open));
    out.insert(
        "settings_tab".into(),
        match ui.settings_tab {
            Some(tab) => JsonValue::String(tab.slug().into()),
            None => JsonValue::Null,
        },
    );
    out.insert("kanban_open".into(), JsonValue::Bool(ui.kanban_open));
    out.insert(
        "ticket_detail_id".into(),
        optional_str_to_json(ui.ticket_detail_id.as_ref().map(TicketId::as_str)),
    );
    out.insert(
        "command_palette_open".into(),
        JsonValue::Bool(ui.command_palette_open),
    );
    out.insert(
        "icon_picker_open".into(),
        JsonValue::Bool(ui.icon_picker_open),
    );
    out.insert(
        "ambient_picker_open".into(),
        JsonValue::Bool(ui.ambient_picker_open),
    );
    out.insert(
        "system_monitor_open".into(),
        JsonValue::Bool(ui.system_monitor_open),
    );
    out.insert(
        "session_tracker_open".into(),
        JsonValue::Bool(ui.session_tracker_open),
    );
    out.insert(
        "runbook_popover_ticket_id".into(),
        optional_str_to_json(ui.runbook_popover_ticket_id.as_ref().map(TicketId::as_str)),
    );
    out.insert("debug_hud_open".into(), JsonValue::Bool(ui.debug_hud_open));
    out.insert(
        "sidebar_mode".into(),
        JsonValue::String(ui.sidebar_mode.as_str().into()),
    );
    out.insert(
        "right_tab".into(),
        match ui.right_tab {
            Some(RightDrawerTab::Tickets) => JsonValue::String("tickets".into()),
            Some(RightDrawerTab::Artifact) => JsonValue::String("artifacts".into()),
            Some(RightDrawerTab::Transcripts) => JsonValue::String("transcripts".into()),
            None => JsonValue::Null,
        },
    );
    JsonValue::Object(out)
}

/// Shared serializer for `WindowsStateSnapshot` (`RULE-027`).
pub fn serialize_windows_state_payload(windows: &WindowsStateSnapshot) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert(
        "main_window_id".into(),
        match windows.main_window_id {
            Some(id) => JsonValue::Integer(i64::from(id)),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "settings_window_id".into(),
        match windows.settings_window_id {
            Some(id) => JsonValue::Integer(i64::from(id)),
            None => JsonValue::Null,
        },
    );
    JsonValue::Object(out)
}

/// Shared serializer for `navigate_ui` responses (`RULE-027`).
pub fn serialize_navigate_ui_payload(
    target: &str,
    action: &str,
    ui: &UiStateSnapshot,
    windows: &WindowsStateSnapshot,
) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("target".into(), JsonValue::String(target.into()));
    out.insert("action".into(), JsonValue::String(action.into()));
    out.insert("ui".into(), serialize_ui_state_payload(ui));
    out.insert("windows".into(), serialize_windows_state_payload(windows));
    JsonValue::Object(out)
}

/// Shared serializer for `toggle_debug_hud` MCP and CLI responses (`RULE-027`).
pub fn serialize_debug_hud_toggle_payload(
    debug_mode: bool,
    debug_hud_open: bool,
    ui: &UiStateSnapshot,
    windows: &WindowsStateSnapshot,
) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("debug_mode".into(), JsonValue::Bool(debug_mode));
    out.insert("debug_hud_open".into(), JsonValue::Bool(debug_hud_open));
    out.insert("ui".into(), serialize_ui_state_payload(ui));
    out.insert("windows".into(), serialize_windows_state_payload(windows));
    JsonValue::Object(out)
}

/// Borrowed snapshot of all live cockpit subsystems serialized by `serialize_cockpit_state` (`RULE-027`).
pub struct CockpitStateSnapshot<'a> {
    /// Core cockpit state machine owning Hosts, Sessions, Panels, and Tickets.
    pub controller: &'a CockpitController,
    /// Buddy state controller projecting species, notes, and custom sprite flags.
    pub buddies: &'a BuddyStateController,
    /// Monotonic timestamp in milliseconds for Buddy projection.
    pub now_ms: u64,
    /// Per-Host live connection statuses keyed by `HostId`.
    pub host_statuses: &'a BTreeMap<HostId, HostConnectionStatus>,
    /// Whether every configured persistent `tmux` Host has completed initial `list-panes` adoption.
    pub tmux_hosts_synced: bool,
    /// Active named theme preset.
    pub theme_preset: ThemePreset,
    /// Active resolved theme RGB palette.
    pub theme_colors: ThemeColors,
    /// Live application settings and ambient preferences snapshot.
    pub settings: &'a SettingsStateSnapshot,
    /// Live UI overlays, modals, Sidebar mode, and right-drawer tab snapshot.
    pub ui: &'a UiStateSnapshot,
    /// Live macOS window `CGWindowID` metadata snapshot.
    pub windows: &'a WindowsStateSnapshot,
    /// Registered Rust -> WASM visualization Panels keyed by Panel ID.
    pub wasm_panels: &'a BTreeMap<String, RegisteredWasmPanel>,
    /// Registered WASM Panel ID currently loaded in the Artifact Panel, if any.
    pub active_wasm_panel_id: Option<&'a str>,
    /// Computed Keep Alive status summary including lid-safe remote Sessions.
    pub keep_alive_summary: &'a KeepAliveSummary,
    /// Whether the Keep Alive clamshell status popover is open.
    pub keep_alive_popover_open: bool,
    /// Latest IOKit power/display probe error, if any.
    pub keep_alive_error: Option<&'a str>,
    /// Active Artifact / WASM Panel metadata snapshot.
    pub artifact: &'a ArtifactStateSnapshot,
    /// Active Center Stage view (`terminal`, `owo_ui`, or `artifact`).
    pub center_view: &'a CenterStageView,
    /// Tickets Panel filter, sync, list, and Dispatch launcher snapshot.
    pub tickets: &'a TicketsStateSnapshot,
    /// Latest top-level cockpit runtime or startup error banner, if any.
    pub last_error: Option<&'a str>,
}

/// Converts an optional string slice into a `JsonValue::String` or `JsonValue::Null`.
fn optional_str_to_json(value: Option<&str>) -> JsonValue {
    match value {
        Some(text) => JsonValue::String(text.to_string()),
        None => JsonValue::Null,
    }
}

/// Converts an unsigned integer count into a signed JSON integer, clamping at `i64::MAX`.
fn usize_to_json(count: usize) -> JsonValue {
    JsonValue::Integer(i64::try_from(count).unwrap_or(i64::MAX))
}

/// Converts a `u64` timestamp or counter into a signed JSON integer, clamping at `i64::MAX`.
fn u64_to_json(value: u64) -> JsonValue {
    JsonValue::Integer(i64::try_from(value).unwrap_or(i64::MAX))
}

/// Shared serializer for Keep Alive status, popover, lid-safe remote Sessions, and probe error (`RULE-027`).
pub fn serialize_keep_alive_payload(
    summary: &KeepAliveSummary,
    popover_open: bool,
    error: Option<&str>,
) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("enabled".into(), JsonValue::Bool(summary.enabled));
    out.insert("popover_open".into(), JsonValue::Bool(popover_open));
    out.insert(
        "power_source".into(),
        JsonValue::String(summary.power_source.as_str().into()),
    );
    out.insert(
        "power_source_label".into(),
        JsonValue::String(summary.power_source.label().into()),
    );
    out.insert(
        "external_display_connected".into(),
        JsonValue::Bool(summary.external_display_connected),
    );
    out.insert(
        "clamshell_behavior".into(),
        JsonValue::String(summary.clamshell_behavior.as_str().into()),
    );
    out.insert(
        "button_label".into(),
        JsonValue::String(summary.button_label.clone()),
    );
    out.insert(
        "headline".into(),
        JsonValue::String(summary.headline.into()),
    );
    out.insert(
        "lid_warning".into(),
        JsonValue::String(summary.lid_warning.into()),
    );
    out.insert(
        "remote_lid_safe_sessions".into(),
        usize_to_json(summary.remote_lid_safe_sessions),
    );
    out.insert(
        "remote_lid_safe_hosts".into(),
        JsonValue::Array(
            summary
                .remote_lid_safe_hosts
                .iter()
                .cloned()
                .map(JsonValue::String)
                .collect(),
        ),
    );
    out.insert(
        "remote_persistence_note".into(),
        JsonValue::String(summary.remote_persistence_note.clone()),
    );
    out.insert("error".into(), optional_str_to_json(error));
    JsonValue::Object(out)
}

/// Shared serializer for an `ArtifactStateSnapshot` (`RULE-027`).
pub fn serialize_artifact_state_payload(artifact: &ArtifactStateSnapshot) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("open".into(), JsonValue::Bool(artifact.open));
    out.insert(
        "panel_visible".into(),
        JsonValue::Bool(artifact.panel_visible),
    );
    out.insert(
        "kind".into(),
        match artifact.kind {
            Some(kind) => JsonValue::String(artifact_kind_wire_name(kind).into()),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "title".into(),
        optional_str_to_json(artifact.title.as_deref()),
    );
    out.insert("url".into(), optional_str_to_json(artifact.url.as_deref()));
    out.insert(
        "root_dir".into(),
        optional_str_to_json(artifact.root_dir.as_deref()),
    );
    out.insert(
        "entry_relative_path".into(),
        optional_str_to_json(artifact.entry_relative_path.as_deref()),
    );
    out.insert(
        "revision".into(),
        match artifact.revision {
            Some(rev) => JsonValue::Integer(i64::try_from(rev).unwrap_or(i64::MAX)),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "active_wasm_panel_id".into(),
        optional_str_to_json(artifact.active_wasm_panel_id.as_deref()),
    );
    out.insert(
        "error".into(),
        optional_str_to_json(artifact.error.as_deref()),
    );
    out.insert(
        "active_session_discovered_count".into(),
        usize_to_json(artifact.active_session_discovered_count),
    );
    out.insert(
        "total_discovered_count".into(),
        usize_to_json(artifact.total_discovered_count),
    );
    let discovered_items: Vec<JsonValue> = artifact
        .discovered
        .iter()
        .take(MAX_CONTROL_STATE_DISCOVERED_ARTIFACTS)
        .map(serialize_discovered_artifact_payload)
        .collect();
    out.insert("discovered".into(), JsonValue::Array(discovered_items));
    JsonValue::Object(out)
}

/// Serializes one `DiscoveredArtifact` entry for `get_state` (`RULE-027`).
fn serialize_discovered_artifact_payload(item: &DiscoveredArtifact) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("session_id".into(), session_id_to_json(item.session_id));
    out.insert(
        "host_id".into(),
        JsonValue::String(item.host_id.as_str().into()),
    );
    out.insert(
        "is_remote_file".into(),
        JsonValue::Bool(item.is_remote_file),
    );
    out.insert(
        "kind".into(),
        JsonValue::String(item.kind.wire_name().into()),
    );
    out.insert(
        "source".into(),
        JsonValue::String(item.source.wire_name().into()),
    );
    out.insert("title".into(), JsonValue::String(item.title.clone()));
    out.insert(
        "target".into(),
        JsonValue::String(item.target.display_target()),
    );
    out.insert(
        "last_seen_seq".into(),
        JsonValue::Integer(i64::try_from(item.last_seen_seq).unwrap_or(i64::MAX)),
    );
    JsonValue::Object(out)
}

/// Shared serializer for a `DispatchLauncherSnapshot` (`RULE-027`).
pub fn serialize_dispatch_launcher_payload(launcher: &DispatchLauncherSnapshot) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("open".into(), JsonValue::Bool(launcher.open));
    out.insert(
        "ticket_id".into(),
        optional_str_to_json(launcher.ticket_id.as_ref().map(TicketId::as_str)),
    );
    out.insert(
        "ticket_title".into(),
        optional_str_to_json(launcher.ticket_title.as_deref()),
    );
    out.insert(
        "host_id".into(),
        optional_str_to_json(launcher.host_id.as_ref().map(HostId::as_str)),
    );
    out.insert(
        "agent".into(),
        optional_str_to_json(launcher.agent.as_deref()),
    );
    out.insert(
        "repo_root".into(),
        optional_str_to_json(launcher.repo_root.as_deref()),
    );
    out.insert(
        "branch".into(),
        optional_str_to_json(launcher.branch.as_deref()),
    );
    out.insert(
        "worktree_path".into(),
        optional_str_to_json(launcher.worktree_path.as_deref()),
    );
    out.insert(
        "preview_error".into(),
        optional_str_to_json(launcher.preview_error.as_deref()),
    );
    out.insert("launching".into(), JsonValue::Bool(launcher.launching));
    out.insert(
        "error".into(),
        optional_str_to_json(launcher.error.as_deref()),
    );
    JsonValue::Object(out)
}

/// Shared serializer for a single `Ticket` JSON object (`RULE-027`).
fn serialize_ticket_item(ticket: &Ticket) -> JsonValue {
    let mut obj = BTreeMap::new();
    obj.insert("id".into(), JsonValue::String(ticket.id.as_str().into()));
    obj.insert(
        "number".into(),
        match i64::try_from(ticket.number) {
            Ok(n) => JsonValue::Integer(n),
            Err(_) => JsonValue::String(ticket.number.to_string()),
        },
    );
    obj.insert(
        "repository".into(),
        JsonValue::String(ticket.repository.clone()),
    );
    obj.insert("title".into(), JsonValue::String(ticket.title.clone()));
    obj.insert(
        "state".into(),
        JsonValue::String(ticket.state.as_str().into()),
    );
    obj.insert(
        "linked_session_id".into(),
        match ticket.linked_session_id {
            Some(session_id) => session_id_to_json(session_id),
            None => JsonValue::Null,
        },
    );
    JsonValue::Object(obj)
}

/// Shared serializer for `dispatch_ticket` and `confirm_ticket_launcher` responses (`RULE-027`).
pub fn serialize_dispatch_result(session_id: SessionId, plan: &DispatchPlan) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("session_id".into(), session_id_to_json(session_id));
    out.insert(
        "ticket_id".into(),
        JsonValue::String(plan.ticket_id.as_str().into()),
    );
    out.insert(
        "host_id".into(),
        JsonValue::String(plan.host_id.to_string()),
    );
    out.insert("branch".into(), JsonValue::String(plan.branch_name.clone()));
    out.insert(
        "worktree_path".into(),
        JsonValue::String(plan.worktree_path.clone()),
    );
    JsonValue::Object(out)
}

/// Shared serializer for a `TicketsStateSnapshot` (`RULE-027`).
pub fn serialize_tickets_state_payload(tickets: &TicketsStateSnapshot) -> JsonValue {
    let mut counts = BTreeMap::new();
    counts.insert("total".into(), usize_to_json(tickets.visible_tickets.len()));
    counts.insert("frontier".into(), usize_to_json(tickets.frontier_count));
    counts.insert("active".into(), usize_to_json(tickets.active_count));
    counts.insert("blocked".into(), usize_to_json(tickets.blocked_count));

    let items: Vec<JsonValue> = tickets
        .visible_tickets
        .iter()
        .map(serialize_ticket_item)
        .collect();

    let mut out = BTreeMap::new();
    out.insert(
        "filter".into(),
        JsonValue::String(tickets.filter.as_str().into()),
    );
    out.insert(
        "current_repo".into(),
        match &tickets.current_repo {
            Some(slug) => JsonValue::String(slug.full_name()),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "watched_repos".into(),
        JsonValue::Array(
            tickets
                .watched_repos
                .iter()
                .map(|slug| JsonValue::String(slug.full_name()))
                .collect(),
        ),
    );
    out.insert("loading".into(), JsonValue::Bool(tickets.loading));
    out.insert(
        "refresh_in_flight".into(),
        JsonValue::Bool(tickets.refresh_in_flight),
    );
    out.insert(
        "sync_phase".into(),
        JsonValue::String(tickets.sync_phase.as_str().into()),
    );
    out.insert(
        "sync_completed".into(),
        usize_to_json(tickets.sync_completed),
    );
    out.insert("sync_total".into(), usize_to_json(tickets.sync_total));
    out.insert(
        "syncing_repo".into(),
        match &tickets.syncing_repo {
            Some(slug) => JsonValue::String(slug.full_name()),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "last_synced_at_ms".into(),
        match tickets.last_synced_at_ms {
            Some(timestamp_ms) => u64_to_json(timestamp_ms),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "config_error".into(),
        optional_str_to_json(tickets.config_error.as_deref()),
    );
    out.insert(
        "status_error".into(),
        optional_str_to_json(tickets.status_error.as_deref()),
    );
    out.insert("counts".into(), JsonValue::Object(counts));
    out.insert("items".into(), JsonValue::Array(items));
    out.insert(
        "dispatch_launcher".into(),
        serialize_dispatch_launcher_payload(&tickets.dispatch_launcher),
    );
    JsonValue::Object(out)
}

/// Shared serializer for unified `get_state` responses across `CockpitShell` and `SimControlServer` (`RULE-027`).
pub fn serialize_cockpit_state(snapshot: &CockpitStateSnapshot<'_>) -> JsonValue {
    let hosts: Vec<JsonValue> = snapshot
        .controller
        .hosts()
        .iter()
        .map(|host| {
            let status = snapshot
                .host_statuses
                .get(&host.id)
                .cloned()
                .unwrap_or(match host.kind {
                    HostKind::Local => HostConnectionStatus::Local,
                    HostKind::RemoteSsh { .. } => HostConnectionStatus::Disconnected,
                });
            let (kind_str, ssh_alias) = match &host.kind {
                HostKind::Local => ("local", None),
                HostKind::RemoteSsh { alias } => ("remote_ssh", Some(alias.as_str())),
            };
            let (reconnect_attempt, connection_error) = match &status {
                HostConnectionStatus::Reconnecting {
                    attempt,
                    last_error,
                } => (
                    JsonValue::Integer(i64::from(*attempt)),
                    optional_str_to_json(last_error.as_deref()),
                ),
                _ => (JsonValue::Null, JsonValue::Null),
            };
            let mut obj = BTreeMap::new();
            obj.insert("id".into(), JsonValue::String(host.id.to_string()));
            obj.insert("label".into(), JsonValue::String(host.label.clone()));
            obj.insert("kind".into(), JsonValue::String(kind_str.into()));
            obj.insert("ssh_alias".into(), optional_str_to_json(ssh_alias));
            obj.insert("is_lid_safe".into(), JsonValue::Bool(host.is_lid_safe));
            obj.insert(
                "connection_status".into(),
                JsonValue::String(status.as_str().into()),
            );
            obj.insert("reconnect_attempt".into(), reconnect_attempt);
            obj.insert("connection_error".into(), connection_error);
            JsonValue::Object(obj)
        })
        .collect();

    let sessions_payload = execute_list_sessions(
        snapshot.controller,
        snapshot.buddies,
        snapshot.now_ms,
        None,
        None,
    );
    let sessions_array = sessions_payload
        .get("sessions")
        .cloned()
        .unwrap_or_else(|| JsonValue::Array(Vec::new()));
    let active_session_id = sessions_payload
        .get("active_session_id")
        .cloned()
        .unwrap_or(JsonValue::Null);

    let panels_payload = serialize_panels_payload(
        snapshot.controller.panels(),
        snapshot.wasm_panels,
        snapshot.active_wasm_panel_id,
    );
    let panels_array = panels_payload
        .get("panels")
        .cloned()
        .unwrap_or_else(|| JsonValue::Array(Vec::new()));
    let wasm_panels_array = panels_payload
        .get("wasm_panels")
        .cloned()
        .unwrap_or_else(|| JsonValue::Array(Vec::new()));

    let mut theme = BTreeMap::new();
    theme.insert(
        "preset".into(),
        JsonValue::String(snapshot.theme_preset.as_str().into()),
    );
    theme.insert("colors".into(), snapshot.theme_colors.to_json());

    let folders: Vec<JsonValue> = snapshot
        .controller
        .folders()
        .iter()
        .enumerate()
        .map(|(order, folder)| serialize_folder_payload(folder, order))
        .collect();

    let mut out = BTreeMap::new();
    out.insert("hosts".into(), JsonValue::Array(hosts));
    out.insert("folders".into(), JsonValue::Array(folders));
    out.insert("sessions".into(), sessions_array);
    out.insert("active_session_id".into(), active_session_id);
    out.insert("panels".into(), panels_array);
    out.insert("wasm_panels".into(), wasm_panels_array);
    out.insert(
        "layout".into(),
        serialize_layout_payload(snapshot.controller),
    );
    out.insert("theme".into(), JsonValue::Object(theme));
    out.insert(
        "settings".into(),
        serialize_settings_state_payload(snapshot.settings),
    );
    out.insert(
        "debug_hud_open".into(),
        JsonValue::Bool(snapshot.ui.debug_hud_open),
    );
    out.insert("ui".into(), serialize_ui_state_payload(snapshot.ui));
    out.insert(
        "windows".into(),
        serialize_windows_state_payload(snapshot.windows),
    );
    out.insert(
        "keep_alive".into(),
        serialize_keep_alive_payload(
            snapshot.keep_alive_summary,
            snapshot.keep_alive_popover_open,
            snapshot.keep_alive_error,
        ),
    );
    out.insert(
        "artifact".into(),
        serialize_artifact_state_payload(snapshot.artifact),
    );
    out.insert("center_view".into(), snapshot.center_view.to_json());
    out.insert(
        "tickets".into(),
        serialize_tickets_state_payload(snapshot.tickets),
    );
    out.insert(
        "tmux_hosts_synced".into(),
        JsonValue::Bool(snapshot.tmux_hosts_synced),
    );
    out.insert(
        "last_error".into(),
        optional_str_to_json(snapshot.last_error),
    );
    JsonValue::Object(out)
}

/// Shared `set_theme` executor used by both `CockpitShell` and `SimControlServer` (`RULE-027`).
pub fn execute_set_theme(
    current_preset: &mut ThemePreset,
    current_colors: &mut ThemeColors,
    preset: Option<ThemePreset>,
    overrides: &ThemeOverrides,
) -> JsonValue {
    if let Some(next_preset) = preset {
        *current_preset = next_preset;
        *current_colors = ThemeColors::from_preset(next_preset);
    }
    *current_colors = current_colors.with_overrides(overrides);
    let mut out = BTreeMap::new();
    out.insert(
        "preset".into(),
        JsonValue::String(current_preset.as_str().into()),
    );
    out.insert("colors".into(), current_colors.to_json());
    JsonValue::Object(out)
}

/// Shared `list_sessions` executor used by both `CockpitShell` and `SimControlServer` (`RULE-027`).
pub fn execute_list_sessions(
    controller: &CockpitController,
    buddies: &BuddyStateController,
    now_ms: u64,
    host_filter: Option<&HostId>,
    status_filter: Option<SessionStatus>,
) -> JsonValue {
    let active_id = controller.active_session_id();
    let projected = buddies.project_buddies(controller, now_ms);
    let sessions: Vec<JsonValue> = controller
        .sessions()
        .iter()
        .filter(|session| host_filter.is_none_or(|filter_host| &session.host_id == filter_host))
        .filter(|session| status_filter.is_none_or(|filter_status| session.status == filter_status))
        .map(|session| {
            let buddy_view = projected
                .iter()
                .find(|buddy| buddy.session_id == session.id);
            let mut entry = serialize_session_payload(session, active_id, buddy_view);
            if let JsonValue::Object(ref mut map) = entry {
                if let Some(driver_id) = controller.coupled_driver_session_id(session.id) {
                    map.insert(
                        "coupled_driver_session_id".into(),
                        session_id_to_json(driver_id),
                    );
                }
                if let Some(parent_id) = controller.coupled_driver_parent_session_id(session.id) {
                    map.insert(
                        "coupled_parent_session_id".into(),
                        session_id_to_json(parent_id),
                    );
                }
            }
            entry
        })
        .collect();
    let mut out = BTreeMap::new();
    out.insert("sessions".into(), JsonValue::Array(sessions));
    out.insert(
        "active_session_id".into(),
        match active_id {
            Some(id) => session_id_to_json(id),
            None => JsonValue::Null,
        },
    );
    JsonValue::Object(out)
}

/// Shared `get_session_status` executor used by both `CockpitShell` and `SimControlServer` (`RULE-027`).
pub fn execute_get_session_status(
    controller: &CockpitController,
    buddies: &BuddyStateController,
    now_ms: u64,
    session_id: SessionId,
) -> Result<JsonValue, ControlError> {
    let session = controller
        .session(session_id)
        .ok_or(CoreError::UnknownSession(session_id))?;
    let projected = buddies.project_buddies(controller, now_ms);
    let buddy_view = projected
        .iter()
        .find(|buddy| buddy.session_id == session_id);
    let mut entry = serialize_session_payload(
        session,
        controller.active_session_id(),
        buddy_view,
    );
    if let JsonValue::Object(ref mut map) = entry {
        if let Some(driver_id) = controller.coupled_driver_session_id(session.id) {
            map.insert(
                "coupled_driver_session_id".into(),
                session_id_to_json(driver_id),
            );
        }
        if let Some(parent_id) = controller.coupled_driver_parent_session_id(session.id) {
            map.insert(
                "coupled_parent_session_id".into(),
                session_id_to_json(parent_id),
            );
        }
    }
    Ok(entry)
}

/// Resolves an optional `SessionId` against `controller`, defaulting to the active Session.
pub fn resolve_target_session_id(
    controller: &CockpitController,
    session_id: Option<SessionId>,
    empty_error: &str,
) -> Result<SessionId, ControlError> {
    let candidate = match session_id {
        Some(explicit) => explicit,
        None => controller
            .active_session_id()
            .ok_or_else(|| ControlError::ExecutionFailed(empty_error.into()))?,
    };
    if controller.session(candidate).is_none() {
        return Err(ControlError::Core(CoreError::UnknownSession(candidate)));
    }
    Ok(candidate)
}

/// Shared `send_keys` executor used by both `CockpitShell` and `SimControlServer` (`RULE-027`).
///
/// Validates all key names, resolves the target Session, and queries terminal modes BEFORE writing
/// any bytes (`PROG-064`), then sends the combined encoded payload in a single `send_raw_input` write.
pub fn execute_send_keys<S: SessionBackend, T: TerminalBackend>(
    runtime: &mut CockpitRuntime<S, T>,
    session_id: Option<SessionId>,
    text: String,
    keys: &[String],
    enter: bool,
    bracketed_paste: bool,
) -> Result<JsonValue, ControlError> {
    let target_id = resolve_target_session_id(
        runtime.controller(),
        session_id,
        "no active session to receive keys",
    )?;
    let parsed_keys: Vec<TerminalKeyInput> = keys
        .iter()
        .map(|name| parse_terminal_key_name(name))
        .collect::<Result<Vec<_>, _>>()?;
    let (terminal_bracketed_paste, app_cursor_keys) = runtime.session_terminal_modes(target_id)?;

    let mut payload = Vec::new();
    if !text.is_empty() {
        if bracketed_paste {
            payload.extend_from_slice(&encode_paste_bytes(&text, terminal_bracketed_paste));
        } else {
            payload.extend_from_slice(text.as_bytes());
        }
    }
    for key_input in &parsed_keys {
        let Some(encoded) = encode_key_input(key_input, app_cursor_keys) else {
            return Err(ControlError::InvalidParams {
                tool: "send_keys".into(),
                message: format!("unsupported key `{}`", key_input.key),
            });
        };
        payload.extend_from_slice(&encoded);
    }
    if enter {
        payload.push(b'\r');
    }

    let sent_bytes = payload.len();
    if !payload.is_empty() {
        runtime.send_raw_input(target_id, &payload)?;
    }

    let mut out = BTreeMap::new();
    out.insert("session_id".into(), session_id_to_json(target_id));
    out.insert(
        "sent_bytes".into(),
        JsonValue::Integer(i64::try_from(sent_bytes).unwrap_or(i64::MAX)),
    );
    Ok(JsonValue::Object(out))
}

/// Shared serializer for a single Sidebar SessionFolder (`RULE-027`).
pub fn serialize_folder_payload(folder: &crate::domain::SessionFolder, order: usize) -> JsonValue {
    let mut obj = BTreeMap::new();
    obj.insert("id".into(), JsonValue::String(folder.id.clone()));
    obj.insert("name".into(), JsonValue::String(folder.name.clone()));
    obj.insert("collapsed".into(), JsonValue::Bool(folder.collapsed));
    obj.insert(
        "order".into(),
        JsonValue::Integer(i64::try_from(order).unwrap_or(i64::MAX)),
    );
    JsonValue::Object(obj)
}

/// Shared serializer for `list_agent_profiles` responses (`RULE-027`).
pub fn serialize_agent_profiles_payload(
    registry: &crate::agents::AgentRegistry,
    default_agent_id: &str,
) -> JsonValue {
    let profiles: Vec<JsonValue> = registry
        .profiles()
        .iter()
        .map(|profile| {
            let mut obj = BTreeMap::new();
            obj.insert("id".into(), JsonValue::String(profile.id.clone()));
            obj.insert("command".into(), JsonValue::String(profile.command.clone()));
            obj.insert(
                "prompt_args".into(),
                JsonValue::Array(
                    profile
                        .prompt_args
                        .iter()
                        .cloned()
                        .map(JsonValue::String)
                        .collect(),
                ),
            );
            obj.insert(
                "skip_permissions_flag".into(),
                optional_str_to_json(profile.skip_permissions_flag.as_deref()),
            );
            obj.insert(
                "scrub_env".into(),
                JsonValue::Array(
                    profile
                        .scrub_env
                        .iter()
                        .cloned()
                        .map(JsonValue::String)
                        .collect(),
                ),
            );
            obj.insert(
                "is_custom".into(),
                JsonValue::Bool(registry.is_custom(&profile.id)),
            );
            obj.insert(
                "is_default".into(),
                JsonValue::Bool(profile.id.eq_ignore_ascii_case(default_agent_id)),
            );
            JsonValue::Object(obj)
        })
        .collect();
    let mut out = BTreeMap::new();
    out.insert("profiles".into(), JsonValue::Array(profiles));
    out.insert(
        "default_agent_id".into(),
        JsonValue::String(default_agent_id.to_string()),
    );
    JsonValue::Object(out)
}

/// Shared executor for `reorder_sidebar_items`, validating all target IDs before mutating (`PROG-064`).
pub fn execute_reorder_sidebar_items<S: SessionBackend, T: TerminalBackend>(
    runtime: &mut CockpitRuntime<S, T>,
    session_ids: Option<&[SessionId]>,
    folder_ids: Option<&[String]>,
) -> Result<JsonValue, ControlError> {
    if let Some(ids) = session_ids {
        for &sid in ids {
            if runtime.controller().session(sid).is_none() {
                return Err(ControlError::Core(CoreError::UnknownSession(sid)));
            }
        }
    }
    if let Some(ids) = folder_ids {
        for fid in ids {
            if runtime.controller().folder(fid).is_none() {
                return Err(ControlError::Core(CoreError::UnknownFolder(fid.clone())));
            }
        }
    }
    if let Some(ids) = session_ids {
        for (target_idx, &sid) in ids.iter().enumerate() {
            runtime.reorder_session(sid, target_idx)?;
        }
    }
    if let Some(ids) = folder_ids {
        for (target_idx, fid) in ids.iter().enumerate() {
            runtime.reorder_folder(fid, target_idx)?;
        }
    }
    let current_session_ids: Vec<JsonValue> = runtime
        .controller()
        .sessions()
        .iter()
        .map(|s| session_id_to_json(s.id))
        .collect();
    let current_folder_ids: Vec<JsonValue> = runtime
        .controller()
        .folders()
        .iter()
        .map(|f| JsonValue::String(f.id.clone()))
        .collect();
    let mut out = BTreeMap::new();
    out.insert("session_ids".into(), JsonValue::Array(current_session_ids));
    out.insert("folder_ids".into(), JsonValue::Array(current_folder_ids));
    Ok(JsonValue::Object(out))
}

/// Shared `read_terminal` executor used by both `CockpitShell` and `SimControlServer` (`RULE-027`).
pub fn execute_read_terminal<S: SessionBackend, T: TerminalBackend>(
    runtime: &mut CockpitRuntime<S, T>,
    session_id: Option<SessionId>,
    scrollback_lines: Option<usize>,
    offset: Option<usize>,
    format: TerminalOutputFormat,
) -> Result<JsonValue, ControlError> {
    let target_id = resolve_target_session_id(
        runtime.controller(),
        session_id,
        "no active session to read",
    )?;
    let (raw_text, scrollback_meta) = if scrollback_lines.is_some() || offset.is_some() {
        let requested_lines = scrollback_lines.unwrap_or(200);
        let tail_offset = offset.unwrap_or(0);
        let max_fetch = requested_lines
            .saturating_add(tail_offset)
            .min(MAX_READ_TERMINAL_SCROLLBACK_LINES + MAX_READ_TERMINAL_OFFSET);
        let lines = runtime.session_recent_text_lines(target_id, max_fetch)?;
        let total = lines.len();
        let end = total.saturating_sub(tail_offset);
        let start = end.saturating_sub(requested_lines);
        let slice = &lines[start..end];
        (
            slice.join("\n"),
            Some((total, slice.len(), tail_offset, requested_lines)),
        )
    } else {
        (runtime.session_visible_text(target_id)?, None)
    };
    let text = match format {
        TerminalOutputFormat::Plain => raw_text,
        TerminalOutputFormat::Markdown => crate::markdown_copy::render_to_markdown(&raw_text),
    };
    let size = runtime.session_terminal_size(target_id)?;
    let session = runtime
        .controller()
        .session(target_id)
        .ok_or(CoreError::UnknownSession(target_id))?;

    let mut out = BTreeMap::new();
    out.insert("session_id".into(), session_id_to_json(session.id));
    out.insert("title".into(), JsonValue::String(session.title.clone()));
    out.insert(
        "host_id".into(),
        JsonValue::String(session.host_id.to_string()),
    );
    out.insert(
        "status".into(),
        JsonValue::String(session.status.as_str().into()),
    );
    out.insert(
        "working_directory".into(),
        match &session.working_directory {
            Some(dir) => JsonValue::String(dir.clone()),
            None => JsonValue::Null,
        },
    );
    out.insert("cols".into(), JsonValue::Integer(i64::from(size.cols())));
    out.insert("rows".into(), JsonValue::Integer(i64::from(size.rows())));
    out.insert("format".into(), JsonValue::String(format.as_str().into()));
    if let Some((total_lines, returned_lines, tail_offset, requested_lines)) = scrollback_meta {
        out.insert(
            "total_lines".into(),
            JsonValue::Integer(i64::try_from(total_lines).unwrap_or(i64::MAX)),
        );
        out.insert(
            "returned_lines".into(),
            JsonValue::Integer(i64::try_from(returned_lines).unwrap_or(i64::MAX)),
        );
        out.insert(
            "offset".into(),
            JsonValue::Integer(i64::try_from(tail_offset).unwrap_or(i64::MAX)),
        );
        out.insert(
            "scrollback_lines".into(),
            JsonValue::Integer(i64::try_from(requested_lines).unwrap_or(i64::MAX)),
        );
    }
    out.insert("text".into(), JsonValue::String(text));
    Ok(JsonValue::Object(out))
}

/// Serializes an optional Session ID with its live Buddy view, returning `JsonValue::Null` if absent (`RULE-027`).
fn serialize_optional_session_by_id(
    controller: &CockpitController,
    buddies: &BuddyStateController,
    now_ms: u64,
    session_id: Option<SessionId>,
) -> JsonValue {
    session_id
        .and_then(|id| execute_get_session_status(controller, buddies, now_ms, id).ok())
        .unwrap_or(JsonValue::Null)
}

/// Shared serializer for `cycle_session` responses (`RULE-027`).
pub fn serialize_cycle_result(
    controller: &CockpitController,
    buddies: &BuddyStateController,
    now_ms: u64,
    direction: CycleDirection,
    focused_id: SessionId,
    activated: bool,
) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("focused".into(), JsonValue::Bool(true));
    out.insert(
        "direction".into(),
        JsonValue::String(direction.as_str().into()),
    );
    out.insert("active_session_id".into(), session_id_to_json(focused_id));
    out.insert(
        "session".into(),
        serialize_optional_session_by_id(controller, buddies, now_ms, Some(focused_id)),
    );
    out.insert("activated".into(), JsonValue::Bool(activated));
    JsonValue::Object(out)
}

/// Shared serializer for `focus_next_attention` responses (`RULE-027`).
pub fn serialize_attention_result(
    controller: &CockpitController,
    buddies: &BuddyStateController,
    now_ms: u64,
    focused_id: Option<SessionId>,
    activated: bool,
) -> JsonValue {
    let active_id = controller.active_session_id();
    let mut out = BTreeMap::new();
    out.insert("focused".into(), JsonValue::Bool(focused_id.is_some()));
    out.insert(
        "active_session_id".into(),
        match active_id {
            Some(id) => session_id_to_json(id),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "session".into(),
        serialize_optional_session_by_id(controller, buddies, now_ms, focused_id),
    );
    out.insert(
        "activated".into(),
        JsonValue::Bool(focused_id.is_some() && activated),
    );
    JsonValue::Object(out)
}

/// Shared serializer for `close_session` responses (`RULE-027`).
pub fn serialize_close_result(controller: &CockpitController, closed_id: SessionId) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("closed".into(), JsonValue::Bool(true));
    out.insert("session_id".into(), session_id_to_json(closed_id));
    out.insert(
        "active_session_id".into(),
        match controller.active_session_id() {
            Some(id) => session_id_to_json(id),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "remaining_sessions".into(),
        JsonValue::Integer(i64::try_from(controller.sessions().len()).unwrap_or(i64::MAX)),
    );
    JsonValue::Object(out)
}

/// Shared serializer for `list_panels` responses (`RULE-027`).
pub fn serialize_panels_payload(
    panels: &[Panel],
    wasm_panels: &BTreeMap<String, RegisteredWasmPanel>,
    active_wasm_id: Option<&str>,
) -> JsonValue {
    let serialized_panels: Vec<JsonValue> = panels
        .iter()
        .map(|panel| {
            let mut obj = BTreeMap::new();
            obj.insert("id".into(), JsonValue::String(panel.id.as_str().into()));
            obj.insert("slot".into(), JsonValue::String(panel.slot.as_str().into()));
            obj.insert("title".into(), JsonValue::String(panel.title.clone()));
            obj.insert("visible".into(), JsonValue::Bool(panel.visible));
            JsonValue::Object(obj)
        })
        .collect();

    let serialized_wasm: Vec<JsonValue> = wasm_panels
        .values()
        .map(|entry| {
            let mut obj = BTreeMap::new();
            obj.insert("id".into(), JsonValue::String(entry.id.clone()));
            obj.insert("title".into(), JsonValue::String(entry.title.clone()));
            obj.insert("path".into(), JsonValue::String(entry.path.clone()));
            obj.insert(
                "active".into(),
                JsonValue::Bool(active_wasm_id == Some(entry.id.as_str())),
            );
            JsonValue::Object(obj)
        })
        .collect();

    let mut root = BTreeMap::new();
    root.insert("panels".into(), JsonValue::Array(serialized_panels));
    root.insert("wasm_panels".into(), JsonValue::Array(serialized_wasm));
    JsonValue::Object(root)
}

/// Serializes a Session's active external PTY share mode into a stable JSON object (`RULE-027`).
fn serialize_session_share_mode(share_mode: &SessionShareMode) -> JsonValue {
    let mut map = BTreeMap::new();
    map.insert("mode".into(), JsonValue::String(share_mode.as_str().into()));
    map.insert(
        "peer_label".into(),
        optional_str_to_json(share_mode.peer_label()),
    );
    JsonValue::Object(map)
}

/// Shared serializer for a single Session + Buddy status object (`RULE-027`).
pub fn serialize_session_payload(
    session: &Session,
    active_session_id: Option<SessionId>,
    buddy_view: Option<&BuddyViewState>,
) -> JsonValue {
    let mut obj = BTreeMap::new();
    obj.insert("session_id".into(), session_id_to_json(session.id));
    obj.insert("title".into(), JsonValue::String(session.title.clone()));
    obj.insert(
        "host_id".into(),
        JsonValue::String(session.host_id.to_string()),
    );
    obj.insert(
        "working_directory".into(),
        match &session.working_directory {
            Some(dir) => JsonValue::String(dir.clone()),
            None => JsonValue::Null,
        },
    );
    obj.insert(
        "status".into(),
        JsonValue::String(session.status.as_str().into()),
    );
    obj.insert(
        "indicator".into(),
        JsonValue::String(session.indicator.as_str().into()),
    );
    obj.insert(
        "share_mode".into(),
        serialize_session_share_mode(&session.share_mode),
    );
    obj.insert(
        "error_message".into(),
        optional_str_to_json(session.error_message.as_deref()),
    );
    obj.insert(
        "unread_attention".into(),
        JsonValue::Bool(session.unread_attention),
    );
    obj.insert("is_helper".into(), JsonValue::Bool(session.is_helper));
    obj.insert(
        "session_primitive".into(),
        JsonValue::String(session.session_primitive_str().into()),
    );
    obj.insert(
        "folder_id".into(),
        optional_str_to_json(session.folder_id.as_deref()),
    );
    obj.insert(
        "active".into(),
        JsonValue::Bool(active_session_id == Some(session.id)),
    );
    obj.insert(
        "linked_ticket_id".into(),
        match &session.linked_ticket_id {
            Some(ticket_id) => JsonValue::String(ticket_id.as_str().into()),
            None => JsonValue::Null,
        },
    );
    obj.insert(
        "context_used_percent".into(),
        match session.telemetry.context_used_percent {
            Some(percent) => JsonValue::Integer(i64::from(percent)),
            None => JsonValue::Null,
        },
    );
    obj.insert(
        "active_subagents".into(),
        match session.telemetry.active_subagents {
            Some(count) => JsonValue::Integer(i64::from(count)),
            None => JsonValue::Null,
        },
    );
    obj.insert(
        "detected_agent".into(),
        JsonValue::String(session.detected_agent.slug().into()),
    );
    obj.insert(
        "webview".into(),
        session
            .webview
            .as_ref()
            .map_or(JsonValue::Null, OwOUiWebViewTarget::to_json),
    );
    obj.insert(
        "external_app".into(),
        match &session.external_app {
            Some(target) => {
                let mut ext = BTreeMap::new();
                ext.insert(
                    "bundle_id".into(),
                    optional_str_to_json(target.bundle_id.as_deref()),
                );
                ext.insert(
                    "app_name".into(),
                    optional_str_to_json(target.app_name.as_deref()),
                );
                ext.insert(
                    "pid".into(),
                    match target.pid {
                        Some(pid) => JsonValue::Integer(i64::from(pid)),
                        None => JsonValue::Null,
                    },
                );
                ext.insert(
                    "surface".into(),
                    target.surface.as_ref().map_or(JsonValue::Null, |surface| {
                        JsonValue::String(ExternalAppTarget::format_surface_spec(surface))
                    }),
                );
                ext.insert(
                    "subtitle".into(),
                    optional_str_to_json(target.subtitle.as_deref()),
                );
                ext.insert(
                    "window_key".into(),
                    optional_str_to_json(target.window_key.as_deref()),
                );
                JsonValue::Object(ext)
            }
            None => JsonValue::Null,
        },
    );
    if let Some(view) = buddy_view {
        obj.insert(
            "buddy_species".into(),
            JsonValue::String(view.species.slug().into()),
        );
        obj.insert("buddy_icon".into(), JsonValue::String(view.icon.wire_id()));
        obj.insert(
            "buddy_note".into(),
            match &view.note {
                Some(note) => JsonValue::String(note.clone()),
                None => JsonValue::Null,
            },
        );
        obj.insert(
            "has_custom_sprite".into(),
            JsonValue::Bool(view.custom_sprite.is_some()),
        );
        obj.insert(
            "custom_buddy_id".into(),
            match &view.custom_buddy_id {
                Some(id) => JsonValue::String(id.clone()),
                None => JsonValue::Null,
            },
        );
    }
    JsonValue::Object(obj)
}

/// Serializes declarative `[mux.apps.<id>]` launchers for `list_configured_apps` responses.
pub fn serialize_configured_apps_payload(apps: &[ConfiguredMuxApp]) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert(
        "apps".into(),
        JsonValue::Array(apps.iter().map(ConfiguredMuxApp::to_json).collect()),
    );
    JsonValue::Object(out)
}

/// Serializes the launch-or-focus result for `launch_configured_app` responses.
pub fn serialize_launch_configured_app_payload(
    app_id: &str,
    session_id: SessionId,
    launched: bool,
    dock: bool,
) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("app_id".into(), JsonValue::String(app_id.to_string()));
    out.insert("session_id".into(), session_id_to_json(session_id));
    out.insert("launched".into(), JsonValue::Bool(launched));
    out.insert("dock".into(), JsonValue::Bool(dock));
    JsonValue::Object(out)
}

/// Serializes declarative workspace presets for `list_presets` responses.
pub fn serialize_presets_list_payload(presets: &[WorkspacePreset]) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert(
        "presets".into(),
        JsonValue::Array(presets.iter().map(WorkspacePreset::to_json).collect()),
    );
    JsonValue::Object(out)
}

/// Serializes the idempotent launch outcome for `launch_preset` responses.
pub fn serialize_launch_preset_payload(
    slug: &str,
    created_folders: &[String],
    created_sessions: &[SessionId],
    skipped_sessions: usize,
) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("slug".into(), JsonValue::String(slug.to_string()));
    out.insert(
        "created_folders".into(),
        JsonValue::Array(
            created_folders
                .iter()
                .map(|name| JsonValue::String(name.clone()))
                .collect(),
        ),
    );
    out.insert(
        "created_sessions".into(),
        JsonValue::Array(
            created_sessions
                .iter()
                .map(|id| session_id_to_json(*id))
                .collect(),
        ),
    );
    out.insert(
        "skipped_sessions".into(),
        JsonValue::Integer(i64::try_from(skipped_sessions).unwrap_or(i64::MAX)),
    );
    JsonValue::Object(out)
}

/// Serializes the saved workspace preset result for `save_preset` responses.
pub fn serialize_save_preset_payload(preset: &WorkspacePreset, path: Option<&Path>) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("preset".into(), preset.to_json());
    if let Some(path) = path {
        out.insert(
            "path".into(),
            JsonValue::String(path.to_string_lossy().into_owned()),
        );
    }
    JsonValue::Object(out)
}

/// Shared serializer for `list_palettes` responses (`RULE-027`).
pub fn serialize_palettes_list_payload(
    registry: &AssetRegistry,
    active_builtin: ThemePreset,
    active_custom_id: Option<&str>,
) -> JsonValue {
    let built_in: Vec<JsonValue> = ThemePreset::ALL
        .iter()
        .map(|preset| {
            let mut m = BTreeMap::new();
            m.insert("id".into(), JsonValue::String(preset.as_str().into()));
            m.insert("label".into(), JsonValue::String(preset.label().into()));
            m.insert("built_in".into(), JsonValue::Bool(true));
            m.insert(
                "active".into(),
                JsonValue::Bool(active_custom_id.is_none() && *preset == active_builtin),
            );
            JsonValue::Object(m)
        })
        .collect();
    let custom: Vec<JsonValue> = registry
        .palettes()
        .values()
        .map(|palette| {
            let mut m = BTreeMap::new();
            m.insert("id".into(), JsonValue::String(palette.id.clone()));
            m.insert("label".into(), JsonValue::String(palette.label.clone()));
            m.insert("built_in".into(), JsonValue::Bool(false));
            m.insert(
                "active".into(),
                JsonValue::Bool(active_custom_id == Some(palette.id.as_str())),
            );
            m.insert("colors".into(), palette.colors.to_json());
            JsonValue::Object(m)
        })
        .collect();
    let mut root = BTreeMap::new();
    root.insert(
        "active_palette".into(),
        JsonValue::String(
            active_custom_id
                .map(str::to_string)
                .unwrap_or_else(|| active_builtin.as_str().into()),
        ),
    );
    root.insert(
        "active_is_custom".into(),
        JsonValue::Bool(active_custom_id.is_some()),
    );
    root.insert("built_in".into(), JsonValue::Array(built_in));
    root.insert("custom".into(), JsonValue::Array(custom));
    JsonValue::Object(root)
}

/// Shared serializer for `list_terminal_themes` responses (`RULE-027`).
pub fn serialize_terminal_themes_payload(active_preset: TerminalPalettePreset) -> JsonValue {
    let presets: Vec<JsonValue> = TerminalPalettePreset::ALL
        .iter()
        .map(|preset| {
            let spec = preset.spec();
            let mut m = BTreeMap::new();
            m.insert("id".into(), JsonValue::String(spec.slug.into()));
            m.insert("label".into(), JsonValue::String(spec.label.into()));
            m.insert("is_light".into(), JsonValue::Bool(spec.is_light));
            m.insert(
                "background".into(),
                JsonValue::String(format_hex_rgb_color(spec.background)),
            );
            m.insert(
                "foreground".into(),
                JsonValue::String(format_hex_rgb_color(spec.foreground)),
            );
            m.insert(
                "cursor".into(),
                JsonValue::String(format_hex_rgb_color(spec.cursor)),
            );
            m.insert(
                "selection_background".into(),
                JsonValue::String(format_hex_rgb_color(spec.selection_bg)),
            );
            m.insert(
                "selection_foreground".into(),
                match spec.selection_fg {
                    Some(rgb) => JsonValue::String(format_hex_rgb_color(rgb)),
                    None => JsonValue::Null,
                },
            );
            m.insert(
                "palette_16".into(),
                JsonValue::Array(
                    spec.ansi
                        .iter()
                        .map(|&rgb| JsonValue::String(format_hex_rgb_color(rgb)))
                        .collect(),
                ),
            );
            JsonValue::Object(m)
        })
        .collect();
    let mut root = BTreeMap::new();
    root.insert(
        "active_preset".into(),
        JsonValue::String(active_preset.slug().into()),
    );
    root.insert("presets".into(), JsonValue::Array(presets));
    JsonValue::Object(root)
}

/// Shared serializer for `import_ghostty_config` responses (`RULE-027`).
pub fn serialize_ghostty_import_payload(
    applied: bool,
    source: &str,
    report: &GhosttyImportReport,
    settings: &SettingsStateSnapshot,
) -> JsonValue {
    let mut root = BTreeMap::new();
    root.insert("applied".into(), JsonValue::Bool(applied));
    root.insert("source".into(), JsonValue::String(source.into()));
    root.insert(
        "applied_keys".into(),
        JsonValue::Array(
            report
                .applied_keys
                .iter()
                .cloned()
                .map(JsonValue::String)
                .collect(),
        ),
    );
    root.insert(
        "ignored_keys".into(),
        JsonValue::Array(
            report
                .ignored_keys
                .iter()
                .cloned()
                .map(JsonValue::String)
                .collect(),
        ),
    );
    root.insert(
        "warnings".into(),
        JsonValue::Array(
            report
                .warnings
                .iter()
                .cloned()
                .map(JsonValue::String)
                .collect(),
        ),
    );
    root.insert(
        "settings".into(),
        serialize_settings_state_payload(settings),
    );
    JsonValue::Object(root)
}

/// Resolves and safely parses a Ghostty configuration from inline `content`, an explicit `path`,
/// or the first existing default macOS Ghostty config path (`RULE-027`, `PROG-064`).
///
/// Uses `symlink_metadata` when probing default paths so symlinked Nix/Stow/dotfiles configs are
/// discovered and resolved read-only by `load_ghostty_config_file`.
pub fn resolve_and_parse_ghostty_import(
    path: Option<&str>,
    content: Option<&str>,
) -> Result<(String, TerminalSettingsUpdate, GhosttyImportReport), ControlError> {
    if path.is_some() && content.is_some() {
        return Err(ControlError::InvalidParams {
            tool: "import_ghostty_config".into(),
            message: "cannot specify both `path` and `content`".into(),
        });
    }
    if let Some(raw_content) = content {
        if raw_content.len() > MAX_GHOSTTY_CONFIG_BYTES {
            return Err(ControlError::InvalidParams {
                tool: "import_ghostty_config".into(),
                message: format!(
                    "`content` exceeds maximum size of {MAX_GHOSTTY_CONFIG_BYTES} bytes"
                ),
            });
        }
        let (update, report) = parse_ghostty_config(raw_content);
        return Ok(("inline".into(), update, report));
    }

    let resolved_path = if let Some(raw_path) = path {
        if raw_path.contains('\0') {
            return Err(ControlError::InvalidParams {
                tool: "import_ghostty_config".into(),
                message: "`path` cannot contain NUL bytes".into(),
            });
        }
        expand_tilde_path(Path::new(raw_path))?
    } else {
        let home = read_home_dir().map_err(|_| {
            ControlError::ExecutionFailed(
                "HOME environment variable is not set; pass an explicit Ghostty config path or inline content".into(),
            )
        })?;
        let candidates = default_ghostty_config_paths(Path::new(&home));
        let mut found: Option<PathBuf> = None;
        for candidate in candidates {
            match std::fs::symlink_metadata(&candidate) {
                Ok(_) => {
                    found = Some(candidate);
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(ControlError::ExecutionFailed(format!(
                        "failed to inspect Ghostty config candidate {}: {err}",
                        candidate.display()
                    )));
                }
            }
        }
        found.ok_or_else(|| {
            ControlError::ExecutionFailed(
                "no Ghostty config found in ~/.config/ghostty/config or ~/Library/Application Support/com.mitchellh.ghostty/config".into(),
            )
        })?
    };

    let (update, report) = load_ghostty_config_file(&resolved_path)
        .map_err(|err| ControlError::ExecutionFailed(err.to_string()))?;
    Ok((resolved_path.display().to_string(), update, report))
}

/// Shared serializer for `list_ambients` responses (`RULE-027`).
pub fn serialize_ambients_list_payload(
    registry: &AssetRegistry,
    active_builtin: AmbientPreset,
    active_custom_id: Option<&str>,
) -> JsonValue {
    let built_in: Vec<JsonValue> = AmbientPreset::ALL
        .iter()
        .map(|preset| {
            let mut m = BTreeMap::new();
            m.insert("id".into(), JsonValue::String(preset.slug().into()));
            m.insert("label".into(), JsonValue::String(preset.label().into()));
            m.insert("built_in".into(), JsonValue::Bool(true));
            m.insert(
                "active".into(),
                JsonValue::Bool(active_custom_id.is_none() && *preset == active_builtin),
            );
            JsonValue::Object(m)
        })
        .collect();
    let custom: Vec<JsonValue> = registry
        .ambients()
        .values()
        .map(|spec| {
            let mut m = BTreeMap::new();
            m.insert("id".into(), JsonValue::String(spec.id.clone()));
            m.insert("label".into(), JsonValue::String(spec.label.clone()));
            m.insert("built_in".into(), JsonValue::Bool(false));
            m.insert(
                "active".into(),
                JsonValue::Bool(active_custom_id == Some(spec.id.as_str())),
            );
            m.insert(
                "gradient_stops".into(),
                JsonValue::Integer(spec.gradient.len() as i64),
            );
            m.insert(
                "layers".into(),
                JsonValue::Integer(spec.layers.len() as i64),
            );
            m.insert(
                "particle_groups".into(),
                JsonValue::Integer(spec.particles.len() as i64),
            );
            m.insert(
                "events".into(),
                JsonValue::Integer(spec.events.len() as i64),
            );
            JsonValue::Object(m)
        })
        .collect();
    let mut root = BTreeMap::new();
    root.insert(
        "active_ambient".into(),
        JsonValue::String(
            active_custom_id
                .map(str::to_string)
                .unwrap_or_else(|| active_builtin.slug().into()),
        ),
    );
    root.insert(
        "active_is_custom".into(),
        JsonValue::Bool(active_custom_id.is_some()),
    );
    root.insert("built_in".into(), JsonValue::Array(built_in));
    root.insert("custom".into(), JsonValue::Array(custom));
    JsonValue::Object(root)
}

/// Shared serializer for `list_buddy_sprites` responses (`RULE-027`).
pub fn serialize_buddy_sprites_list_payload(
    registry: &AssetRegistry,
    active_workspace_buddy_id: Option<&str>,
) -> JsonValue {
    let custom: Vec<JsonValue> = registry
        .buddies()
        .values()
        .map(|buddy| {
            let mut value = buddy.summary_to_json();
            if let JsonValue::Object(ref mut m) = value {
                m.insert(
                    "active_for_all".into(),
                    JsonValue::Bool(active_workspace_buddy_id == Some(buddy.id.as_str())),
                );
            }
            value
        })
        .collect();
    let mut root = BTreeMap::new();
    root.insert(
        "active_workspace_buddy_id".into(),
        match active_workspace_buddy_id {
            Some(id) => JsonValue::String(id.to_string()),
            None => JsonValue::Null,
        },
    );
    root.insert("buddies".into(), JsonValue::Array(custom));
    JsonValue::Object(root)
}

/// Shared serializer for `list_tickets` responses (`RULE-027`).
pub fn serialize_tickets_payload(
    tickets: &[Ticket],
    state_filter: Option<TicketState>,
    repo_filter: Option<&RepoSlug>,
) -> JsonValue {
    let items: Vec<JsonValue> = tickets
        .iter()
        .filter(|ticket| state_filter.is_none_or(|state| ticket.state == state))
        .filter(|ticket| {
            repo_filter.is_none_or(|slug| ticket.repository.eq_ignore_ascii_case(&slug.full_name()))
        })
        .map(serialize_ticket_item)
        .collect();

    let mut root = BTreeMap::new();
    root.insert("tickets".into(), JsonValue::Array(items));
    JsonValue::Object(root)
}

/// Shared Buddy sprite override execution helper (`RULE-027`).
pub fn apply_buddy_sprite_command(
    controller: &CockpitController,
    buddies: &mut BuddyStateController,
    session_id: SessionId,
    sprite: BuddySpriteCommand,
) -> Result<JsonValue, ControlError> {
    if controller.session(session_id).is_none() {
        return Err(ControlError::Core(CoreError::UnknownSession(session_id)));
    }
    let mut out = BTreeMap::new();
    out.insert("session_id".into(), session_id_to_json(session_id));
    match sprite {
        BuddySpriteCommand::Species(species) => {
            buddies.set_species_override(session_id, species);
            out.insert("mode".into(), JsonValue::String("species".into()));
            out.insert("species".into(), JsonValue::String(species.slug().into()));
        }
        BuddySpriteCommand::Icon(icon) => {
            buddies.set_icon_override(session_id, icon);
            out.insert("mode".into(), JsonValue::String("icon".into()));
            out.insert("icon".into(), JsonValue::String(icon.wire_id()));
            out.insert("pack".into(), JsonValue::String(icon.pack().slug().into()));
        }
        BuddySpriteCommand::CustomBuddy { id } => {
            return Err(ControlError::ExecutionFailed(format!(
                "custom buddy `{id}` requires AssetRegistry resolution"
            )));
        }
        BuddySpriteCommand::CustomRgba {
            width,
            height,
            rgba,
            ..
        } => {
            buddies.set_custom_sprite(session_id, width, height, rgba)?;
            out.insert("mode".into(), JsonValue::String("custom_rgba".into()));
            out.insert("width".into(), JsonValue::Integer(i64::from(width)));
            out.insert("height".into(), JsonValue::Integer(i64::from(height)));
        }
        BuddySpriteCommand::Clear => {
            buddies.clear_sprite_override(session_id);
            out.insert("mode".into(), JsonValue::String("default".into()));
        }
    }
    Ok(JsonValue::Object(out))
}

/// Shared Buddy note execution helper (`RULE-027`).
pub fn apply_buddy_note_command(
    controller: &CockpitController,
    buddies: &mut BuddyStateController,
    session_id: SessionId,
    note: Option<String>,
) -> Result<JsonValue, ControlError> {
    if controller.session(session_id).is_none() {
        return Err(ControlError::Core(CoreError::UnknownSession(session_id)));
    }
    buddies.set_note(session_id, note.clone())?;
    let mut out = BTreeMap::new();
    out.insert("session_id".into(), session_id_to_json(session_id));
    out.insert(
        "note".into(),
        match note {
            Some(text) => JsonValue::String(text.trim().to_string()),
            None => JsonValue::Null,
        },
    );
    Ok(JsonValue::Object(out))
}

/// Port trait implemented by the live OwO Mux desktop shell (`UnixControlClient` over `control.sock`)
/// and by `SimControlServer` in memory (`PROG-038`, `PROG-039`, `AGENTS.md`).
pub trait ControlServer: Send {
    /// Executes a validated `ControlCommand` and returns a structured JSON result payload.
    fn execute(&mut self, command: ControlCommand) -> Result<JsonValue, ControlError>;
}

/// Validated JSON-RPC 2.0 request or notification envelope parsed from a wire line.
struct JsonRpcEnvelope {
    /// Request identifier (`None` for notifications, which must receive no reply).
    id: Option<JsonValue>,
    /// JSON-RPC method name (such as `"initialize"`, `"ping"`, `"tools/list"`, or `"tools/call"`).
    method: String,
    /// Raw JSON `params` payload, defaulting to `JsonValue::Null` when omitted.
    params: JsonValue,
}

/// Parses a single JSON-RPC 2.0 line, returning `(error_id, ControlError)` on malformed JSON or invalid envelope fields.
fn parse_jsonrpc_envelope(line: &str) -> Result<JsonRpcEnvelope, (JsonValue, ControlError)> {
    let parsed = parse_json(line.trim()).map_err(|err| (JsonValue::Null, err))?;
    let Some(obj) = parsed.as_object() else {
        return Err((
            JsonValue::Null,
            ControlError::InvalidRequest("JSON-RPC request must be a JSON object".into()),
        ));
    };

    let id = match obj.get("id") {
        None => None,
        Some(value @ (JsonValue::Null | JsonValue::Integer(_) | JsonValue::String(_))) => {
            Some(value.clone())
        }
        Some(_) => {
            return Err((
                JsonValue::Null,
                ControlError::InvalidRequest(
                    "JSON-RPC `id` must be a string, integer, or null".into(),
                ),
            ));
        }
    };
    let error_id = id.clone().unwrap_or(JsonValue::Null);

    if obj.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0") {
        return Err((
            error_id,
            ControlError::InvalidRequest(
                "missing or invalid `jsonrpc` version (expected \"2.0\")".into(),
            ),
        ));
    }
    let Some(method) = obj.get("method").and_then(JsonValue::as_str) else {
        return Err((
            error_id,
            ControlError::InvalidRequest("missing string field `method`".into()),
        ));
    };

    let params = obj.get("params").cloned().unwrap_or(JsonValue::Null);
    Ok(JsonRpcEnvelope {
        id,
        method: method.to_string(),
        params,
    })
}

/// Evaluates a `tools/call` tool name and parsed `ControlCommand` against `policy` fail-closed (`PROG-064`).
fn parse_and_evaluate_tool_call(
    params: &JsonValue,
    policy: McpPolicy,
) -> Result<(ControlCommand, McpPolicyDecision), ControlError> {
    let (tool_name, arguments) = extract_call_params("tools/call", params)?;
    let _pre_decision = policy.evaluate_tool_name(tool_name)?;
    let command = ControlCommand::from_tool_call(tool_name, &arguments)?;
    let decision = policy.evaluate_command(&command)?;
    Ok((command, decision))
}

/// Returns `true` for the cockpit CLI commands exposed on the native `owo-mux ctl` (`ctl/call`) channel.
fn is_ctl_tool_name(tool_name: &str) -> bool {
    tool_tier_by_name(tool_name).is_some()
}

/// Classification of a `control.sock` peer's process ancestry relative to OwO Mux's own PTY sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlPeerOrigin {
    /// Peer was verified outside all active OwO Mux PTY process trees (e.g., external terminal or `OwO Macros.app`).
    External,
    /// Peer is an active OwO Mux PTY child process or descends from one.
    InsidePty {
        /// Connecting peer process ID reported by macOS `LOCAL_PEERPID`.
        peer_pid: u32,
        /// Matching OwO Mux PTY root process ID found in the peer's ancestry chain.
        pty_pid: u32,
    },
    /// Peer is an active OwO Helper PTY child process or descends from one (verified via `LOCAL_PEERPID` / controlling TTY).
    HelperPty {
        /// Connecting peer process ID reported by macOS `LOCAL_PEERPID`.
        peer_pid: u32,
        /// Matching OwO Helper PTY root process ID found in the peer's ancestry chain.
        pty_pid: u32,
        /// Owning OwO Helper `SessionId` verified against `ActivePtyPidSnapshot.helper_session_ids`.
        session_id: SessionId,
    },
    /// Peer process ID or ancestry chain could not be verified, so `ctl/call` fails closed.
    Unverified,
}

impl ControlPeerOrigin {
    /// Returns `true` when `ctl/call` must enforce `McpPolicy` fail-closed on orchestrate-tier mutations.
    pub const fn enforces_orchestrate_policy(self) -> bool {
        matches!(self, Self::InsidePty { .. } | Self::Unverified)
    }

    /// Returns `true` when the peer was verified as descending from an active OwO Helper PTY session.
    pub const fn is_helper_pty(self) -> bool {
        matches!(self, Self::HelperPty { .. })
    }
}

/// Computes the effective `McpPolicy` for a connecting `control.sock` peer.
///
/// Normal PTYs (`InsidePty`), `External`, and `Unverified` peers keep `policy` unchanged.
/// Verified `HelperPty` peers respect `McpPolicyTier::Off` and `ReadOnly` fail-closed, but under
/// `Allow` or `PromptUser` bypass `deny_pty_descendants` and enable `prompt_user_staging` so
/// orchestrate calls route through Pillar 5 Micro-Approval Cards instead of dead-ending with `capability_denied`.
const fn effective_policy_for_peer(policy: McpPolicy, peer_origin: ControlPeerOrigin) -> McpPolicy {
    if !peer_origin.is_helper_pty() {
        return policy;
    }
    match policy.tier {
        McpPolicyTier::Off | McpPolicyTier::ReadOnly => policy,
        McpPolicyTier::Allow if policy.allow_orchestrate => McpPolicy {
            tier: policy.tier,
            allow_orchestrate: true,
            deny_pty_descendants: false,
            verify_peer_token: policy.verify_peer_token,
            prompt_user_staging: false,
        },
        McpPolicyTier::Allow | McpPolicyTier::PromptUser => McpPolicy {
            tier: policy.tier,
            allow_orchestrate: policy.allow_orchestrate,
            deny_pty_descendants: false,
            verify_peer_token: policy.verify_peer_token,
            prompt_user_staging: true,
        },
    }
}

/// Classifies `peer_pid` against `pty_root_pids` by walking parent PIDs through `parent_pid_lookup` (`PROG-038`).
///
/// Fails closed (`ControlPeerOrigin::Unverified`) if `peer_pid == 0`, if any queried process cannot
/// be inspected, if a parent-PID cycle is observed, or if ancestry depth exceeds
/// `MAX_PROCESS_ANCESTRY_DEPTH`. Returns `ControlPeerOrigin::InsidePty` as soon as `peer_pid` or
/// any ancestor appears in `pty_root_pids`, and `ControlPeerOrigin::External` only once the chain
/// cleanly reaches PID `0` or `1` without intersecting `pty_root_pids`.
pub fn classify_peer_origin<F>(
    peer_pid: u32,
    pty_root_pids: &HashSet<u32>,
    mut parent_pid_lookup: F,
) -> ControlPeerOrigin
where
    F: FnMut(u32) -> Option<u32>,
{
    if peer_pid == 0 {
        return ControlPeerOrigin::Unverified;
    }
    if pty_root_pids.contains(&peer_pid) {
        return ControlPeerOrigin::InsidePty {
            peer_pid,
            pty_pid: peer_pid,
        };
    }

    let mut current = peer_pid;
    let mut visited = HashSet::new();
    visited.insert(current);

    for _ in 0..MAX_PROCESS_ANCESTRY_DEPTH {
        let Some(ppid) = parent_pid_lookup(current) else {
            return ControlPeerOrigin::Unverified;
        };
        if pty_root_pids.contains(&ppid) {
            return ControlPeerOrigin::InsidePty {
                peer_pid,
                pty_pid: ppid,
            };
        }
        if ppid <= 1 {
            return ControlPeerOrigin::External;
        }
        if !visited.insert(ppid) {
            return ControlPeerOrigin::Unverified;
        }
        current = ppid;
    }

    ControlPeerOrigin::Unverified
}

/// Snapshot of live local PTY / `tmux` root PIDs and attached `SessionId` ownership for `control.sock` peer auth.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivePtyPidSnapshot {
    /// Every active local PTY/pane root PID (plus local `tmux` server and unattached pane PIDs).
    pub root_pids: HashSet<u32>,
    /// Mapping from each attached Session's local PTY/pane root PID to its owning `SessionId`.
    pub session_by_root_pid: HashMap<u32, SessionId>,
    /// Active OwO Helper `SessionId`s permitted to route trusted helper MCP/ctl orchestration via Micro-Approval Cards.
    pub helper_session_ids: HashSet<SessionId>,
}

/// Resolves a verified PTY `(peer_pid, pty_pid)` pair into `HelperPty` when its owning `SessionId`
/// is present in `snapshot.helper_session_ids`, or fail-closed `InsidePty` otherwise.
fn resolve_pty_origin(
    peer_pid: u32,
    pty_pid: u32,
    snapshot: &ActivePtyPidSnapshot,
) -> (ControlPeerOrigin, Option<SessionId>) {
    let owner = snapshot.session_by_root_pid.get(&pty_pid).copied();
    let origin = match owner {
        Some(session_id) if snapshot.helper_session_ids.contains(&session_id) => {
            ControlPeerOrigin::HelperPty {
                peer_pid,
                pty_pid,
                session_id,
            }
        }
        _ => ControlPeerOrigin::InsidePty { peer_pid, pty_pid },
    };
    (origin, owner)
}

/// Classifies `peer_pid` using both parent-PID ancestry and controlling-TTY device matching while
/// also resolving the owning `SessionId` when the peer belongs to an attached local PTY Session.
pub fn classify_peer_origin_with_session<F>(
    peer_pid: u32,
    peer_tdev: Option<u32>,
    snapshot: &ActivePtyPidSnapshot,
    tdev_to_root_pid: &HashMap<u32, u32>,
    parent_pid_lookup: F,
) -> (ControlPeerOrigin, Option<SessionId>)
where
    F: FnMut(u32) -> Option<u32>,
{
    if peer_pid == 0 {
        return (ControlPeerOrigin::Unverified, None);
    }
    if let Some(tdev) = peer_tdev
        && tdev != 0
        && tdev != u32::MAX
        && let Some(&matched_root_pid) = tdev_to_root_pid.get(&tdev)
    {
        return resolve_pty_origin(peer_pid, matched_root_pid, snapshot);
    }
    let origin = classify_peer_origin(peer_pid, &snapshot.root_pids, parent_pid_lookup);
    match origin {
        ControlPeerOrigin::InsidePty { pty_pid, .. } => {
            resolve_pty_origin(peer_pid, pty_pid, snapshot)
        }
        ControlPeerOrigin::HelperPty { session_id, .. } => (origin, Some(session_id)),
        ControlPeerOrigin::External | ControlPeerOrigin::Unverified => (origin, None),
    }
}

/// Returns `true` when `target_pid` belongs strictly to the same PTY process tree as `(peer_pid, pty_pid)`:
/// either `target_pid == peer_pid`, `target_pid == pty_pid`, or `target_pid` is a descendant of
/// `peer_pid` / `pty_pid` (`PROG-038`).
fn pid_matches_pty_peer_ancestry<F>(
    target_pid: u32,
    peer_pid: u32,
    pty_pid: u32,
    mut parent_pid_lookup: F,
) -> bool
where
    F: FnMut(u32) -> Option<u32>,
{
    if target_pid <= 1 || peer_pid <= 1 || pty_pid <= 1 {
        return false;
    }
    if target_pid == peer_pid || target_pid == pty_pid {
        return true;
    }
    // Walk up from `target_pid` stopping at PID 1 so only processes inside this PTY's subtree (`pty_pid`) match.
    let mut current = target_pid;
    let mut visited = HashSet::new();
    visited.insert(current);
    for _ in 0..MAX_PROCESS_ANCESTRY_DEPTH {
        let Some(ppid) = parent_pid_lookup(current) else {
            return false;
        };
        if ppid == peer_pid || ppid == pty_pid {
            return true;
        }
        if ppid <= 1 || !visited.insert(ppid) {
            return false;
        }
        current = ppid;
    }
    false
}

/// Enforces fail-closed session-ownership authorization for external-app adoption, status updates,
/// and release commands invoked from inside a PTY or unverified peer (`RULE-025`, `PROG-064`).
///
/// External peers and verified OwO Helper PTYs may target any existing Session. Normal PTY peers
/// (`ControlPeerOrigin::InsidePty`) may only adopt, update status on, or release their own local
/// PTY Session; cross-session targets and unverified peers are rejected with `ControlError::CapabilityDenied`.
pub fn authorize_command_for_peer(
    command: &ControlCommand,
    peer_origin: ControlPeerOrigin,
    peer_session_id: Option<SessionId>,
) -> Result<(), ControlError> {
    authorize_command_for_peer_with_target(
        command,
        peer_origin,
        peer_session_id,
        true,
        None,
        |_| None,
    )
}

/// Enforces fail-closed session-ownership authorization with optional target `ExternalAppTarget`
/// inspection when `deny_pty_descendants` is enabled so `InsidePty` peers can release or update
/// status on their own secondary `window_key` external-app sessions whose `pid` matches the peer
/// process/ancestry (`RULE-025`, `PROG-064`). When `deny_pty_descendants` is `false`, sibling
/// external-app operations are permitted.
pub fn authorize_command_for_peer_with_target<F>(
    command: &ControlCommand,
    peer_origin: ControlPeerOrigin,
    peer_session_id: Option<SessionId>,
    deny_pty_descendants: bool,
    target_external_app: Option<&ExternalAppTarget>,
    parent_pid_lookup: F,
) -> Result<(), ControlError>
where
    F: FnMut(u32) -> Option<u32>,
{
    if !deny_pty_descendants
        || matches!(
            peer_origin,
            ControlPeerOrigin::External | ControlPeerOrigin::HelperPty { .. }
        )
    {
        return Ok(());
    }
    let (target_session_id, action_verb, allow_secondary_window_key) = match command {
        ControlCommand::RegisterExternalAppSession {
            adopt_session_id: Some(target_id),
            ..
        } => (*target_id, "adopt", false),
        ControlCommand::ReleaseExternalAppSession { session_id } => (*session_id, "release", true),
        ControlCommand::SetSessionStatus { session_id, .. } => {
            (*session_id, "update status for", true)
        }
        _ => return Ok(()),
    };
    if let ControlPeerOrigin::InsidePty { peer_pid, pty_pid } = peer_origin {
        if peer_session_id == Some(target_session_id) {
            return Ok(());
        }
        if allow_secondary_window_key
            && let Some(ext) = target_external_app
            && ext.window_key.is_some()
            && let Some(target_pid) = ext.pid
            && pid_matches_pty_peer_ancestry(target_pid, peer_pid, pty_pid, parent_pid_lookup)
        {
            return Ok(());
        }
    }
    let reason = match peer_origin {
        ControlPeerOrigin::InsidePty { peer_pid, pty_pid } => match peer_session_id {
            Some(owner_id) => format!(
                "permission denied: PTY peer may only {action_verb} its own session (peer pid {peer_pid}, pty root pid {pty_pid}, owner {owner_id}, target {target_session_id})"
            ),
            None => format!(
                "permission denied: PTY peer may only {action_verb} its own session (peer pid {peer_pid}, pty root pid {pty_pid} is not mapped to {target_session_id})"
            ),
        },
        ControlPeerOrigin::Unverified
        | ControlPeerOrigin::External
        | ControlPeerOrigin::HelperPty { .. } => format!(
            "permission denied: peer process ownership could not be verified to {action_verb} {target_session_id} (fail-closed)"
        ),
    };
    Err(ControlError::CapabilityDenied {
        tool: command.tool_name().to_string(),
        tier: command.tier(),
        reason,
    })
}

/// Classifies `peer_pid` using both parent-PID ancestry and controlling-TTY device matching (`PROG-038`).
///
/// If `peer_tdev` matches any active OwO Mux PTY controlling TTY device in `pty_tdevs` (excluding
/// `0` and `u32::MAX` `NODEV`), returns `ControlPeerOrigin::InsidePty` immediately — closing
/// non-`setsid` double-fork reparenting to PID `1`. Otherwise delegates to `classify_peer_origin`.
pub fn classify_peer_origin_with_tty<F>(
    peer_pid: u32,
    peer_tdev: Option<u32>,
    pty_root_pids: &HashSet<u32>,
    pty_tdevs: &HashSet<u32>,
    parent_pid_lookup: F,
) -> ControlPeerOrigin
where
    F: FnMut(u32) -> Option<u32>,
{
    if peer_pid == 0 {
        return ControlPeerOrigin::Unverified;
    }
    if let Some(tdev) = peer_tdev
        && tdev != 0
        && tdev != u32::MAX
        && pty_tdevs.contains(&tdev)
    {
        return ControlPeerOrigin::InsidePty {
            peer_pid,
            pty_pid: peer_pid,
        };
    }
    classify_peer_origin(peer_pid, pty_root_pids, parent_pid_lookup)
}

/// Validates and authorizes a native `ctl/call` request arriving over the user-only `0o600` control socket.
///
/// Restricts `ctl/call` to the explicit `owo-mux ctl` command allowlist, enforces `McpPolicy`
/// fail-closed on orchestrate-tier commands whenever `peer_origin` is inside an active OwO Mux PTY
/// or could not be verified (`PROG-064`), and validates full `ControlCommand::from_tool_call` schema.
fn parse_and_authorize_ctl_call(
    params: &JsonValue,
    policy: McpPolicy,
    peer_origin: ControlPeerOrigin,
) -> Result<(ControlCommand, McpPolicyDecision), ControlError> {
    let (tool_name, arguments) = extract_call_params("ctl/call", params)?;
    if !is_ctl_tool_name(tool_name) {
        return Err(ControlError::UnknownTool(tool_name.to_string()));
    }
    let enforces_tier_policy = peer_origin.is_helper_pty()
        || matches!(
            policy.tier,
            McpPolicyTier::Off | McpPolicyTier::ReadOnly | McpPolicyTier::PromptUser
        );
    if enforces_tier_policy {
        let _ = policy.evaluate_tool_name(tool_name)?;
    }
    if policy.deny_pty_descendants
        && peer_origin.enforces_orchestrate_policy()
        && let Some(tier) = tool_tier_by_name(tool_name)
        && tier == CapabilityTier::Orchestrate
    {
        return Err(ctl_orchestrate_denied_error(tool_name, tier, peer_origin));
    }
    let command = ControlCommand::from_tool_call(tool_name, &arguments)?;
    let decision = if enforces_tier_policy {
        policy.evaluate_command(&command)?
    } else {
        McpPolicyDecision::Allow
    };
    if (policy.deny_pty_descendants || !policy.allow_orchestrate)
        && peer_origin.enforces_orchestrate_policy()
        && command.tier() == CapabilityTier::Orchestrate
        && decision == McpPolicyDecision::Allow
    {
        return Err(ctl_orchestrate_denied_error(
            command.tool_name(),
            command.tier(),
            peer_origin,
        ));
    }
    Ok((command, decision))
}

/// Builds a clear fail-closed `ControlError::CapabilityDenied` explaining why an orchestrate `ctl/call` was blocked.
fn ctl_orchestrate_denied_error(
    tool_name: &str,
    tier: CapabilityTier,
    peer_origin: ControlPeerOrigin,
) -> ControlError {
    let reason = match peer_origin {
        ControlPeerOrigin::InsidePty { peer_pid, pty_pid } => format!(
            "ctl/call `{tool_name}` rejected from inside OwO Mux PTY (peer pid {peer_pid}, pty root pid {pty_pid}): blocked by active policy (`deny_pty_descendants = true` or `allow_orchestrate = false`)"
        ),
        ControlPeerOrigin::Unverified
        | ControlPeerOrigin::External
        | ControlPeerOrigin::HelperPty { .. } => format!(
            "ctl/call `{tool_name}` rejected because peer process ancestry could not be verified (fail-closed under active policy)"
        ),
    };
    ControlError::CapabilityDenied {
        tool: tool_name.to_string(),
        tier,
        reason,
    }
}

/// Extracts `(name, arguments)` from a `tools/call` or `ctl/call` JSON-RPC params object (`RULE-027`).
fn extract_call_params<'a>(
    method_label: &str,
    params: &'a JsonValue,
) -> Result<(&'a str, JsonValue), ControlError> {
    let Some(params_obj) = params.as_object() else {
        return Err(ControlError::InvalidParams {
            tool: method_label.into(),
            message: format!("{method_label} params must be a JSON object"),
        });
    };
    let Some(tool_name) = params_obj.get("name").and_then(JsonValue::as_str) else {
        return Err(ControlError::InvalidParams {
            tool: method_label.into(),
            message: format!("{method_label} requires string field `name`"),
        });
    };
    let arguments = params_obj
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| JsonValue::Object(BTreeMap::new()));
    Ok((tool_name, arguments))
}

/// Pure-Rust MCP JSON-RPC 2.0 protocol handler enforcing the Pillar 5 capability and `prompt-user` Micro-Approval Card boundary.
pub struct McpServer<S: ControlServer> {
    /// Fail-closed capability policy governing which MCP tools are advertised, executed, or staged.
    policy: McpPolicy,
    /// Underlying `ControlServer` adapter executing validated `ControlCommand`s.
    backend: S,
    /// Bounded queue of staged `prompt-user` Micro-Approval Cards for in-process callers/tests.
    approvals: McpApprovalQueue,
    /// When `true`, forwards `prompt-user`, `get_approval`, and `request_orchestrate` to `backend` (`control.sock`).
    forward_approvals_to_backend: bool,
}

impl<S: ControlServer> McpServer<S> {
    /// Creates an MCP protocol handler gated by `policy` over `backend`.
    pub fn new(policy: McpPolicy, backend: S) -> Self {
        Self {
            policy,
            backend,
            approvals: McpApprovalQueue::new(),
            forward_approvals_to_backend: false,
        }
    }

    /// Creates an MCP protocol handler that forwards `prompt-user` staging and approval status
    /// queries to the remote `ControlServer` (`control.sock`) so the desktop app owns the queue.
    pub fn with_remote_approvals(policy: McpPolicy, backend: S) -> Self {
        Self {
            policy,
            backend,
            approvals: McpApprovalQueue::new(),
            forward_approvals_to_backend: true,
        }
    }

    /// Returns a read-only reference to the underlying `ControlServer`.
    pub const fn backend(&self) -> &S {
        &self.backend
    }

    /// Returns the active `McpPolicy`.
    pub const fn policy(&self) -> McpPolicy {
        self.policy
    }

    /// Returns a read-only reference to the staged Micro-Approval Card queue.
    pub const fn approvals(&self) -> &McpApprovalQueue {
        &self.approvals
    }

    /// Returns a mutable reference to the staged Micro-Approval Card queue for human UI resolution.
    pub fn approvals_mut(&mut self) -> &mut McpApprovalQueue {
        &mut self.approvals
    }

    /// Resolves a staged Micro-Approval Card from the human UI path (single-use, fail-closed on Deny).
    pub fn resolve_approval(
        &mut self,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<Option<JsonValue>, ControlError> {
        let resolved = self
            .approvals
            .resolve_at(approval_id, decision, current_epoch_ms())?;
        let Some(action) = resolved.approved_action else {
            return Ok(None);
        };
        match action {
            StagedApprovalAction::EnableOrchestrate { .. } => {
                self.policy.allow_orchestrate = true;
                let mut out = BTreeMap::new();
                out.insert("allow_orchestrate".into(), JsonValue::Bool(true));
                out.insert("approval_id".into(), JsonValue::String(resolved.card.id));
                Ok(Some(JsonValue::Object(out)))
            }
            StagedApprovalAction::ExecuteCommand(command) => {
                self.backend.execute(command).map(Some)
            }
        }
    }

    /// Processes one newline-delimited JSON-RPC 2.0 request line, returning `None` for valid notifications.
    pub fn handle_json_line(&mut self, line: &str) -> Option<String> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let envelope = match parse_jsonrpc_envelope(trimmed) {
            Ok(envelope) => envelope,
            Err((error_id, err)) => {
                return Some(jsonrpc_error_line(
                    error_id,
                    err.jsonrpc_code(),
                    &err.to_string(),
                ));
            }
        };

        let Some(response_id) = envelope.id else {
            // Valid JSON-RPC 2.0 notification (such as `notifications/initialized`) emits no reply.
            return None;
        };

        match envelope.method.as_str() {
            "initialize" => Some(jsonrpc_result_line(response_id, build_initialize_result())),
            "ping" => Some(jsonrpc_result_line(
                response_id,
                JsonValue::Object(BTreeMap::new()),
            )),
            "tools/list" => Some(jsonrpc_result_line(
                response_id,
                build_tools_list_result(self.policy),
            )),
            "tools/call" => {
                let (command, decision) =
                    match parse_and_evaluate_tool_call(&envelope.params, self.policy) {
                        Ok(evaluated) => evaluated,
                        Err(err) => {
                            return Some(jsonrpc_error_line(
                                response_id,
                                err.jsonrpc_code(),
                                &err.to_string(),
                            ));
                        }
                    };
                if decision == McpPolicyDecision::PromptUser && !self.forward_approvals_to_backend {
                    return match self.approvals.stage_command(command) {
                        Ok(card) => Some(jsonrpc_result_line(
                            response_id,
                            wrap_mcp_tool_success(card.to_prompt_user_payload()),
                        )),
                        Err(err) => Some(jsonrpc_result_line(
                            response_id,
                            wrap_mcp_tool_error(&err.to_string()),
                        )),
                    };
                }
                if !self.forward_approvals_to_backend {
                    match command {
                        ControlCommand::GetApproval { approval_id } => {
                            return match self.approvals.get_at(&approval_id, current_epoch_ms()) {
                                Some(card) => Some(jsonrpc_result_line(
                                    response_id,
                                    wrap_mcp_tool_success(card.to_status_payload()),
                                )),
                                None => Some(jsonrpc_result_line(
                                    response_id,
                                    wrap_mcp_tool_error(&format!(
                                        "approval card `{approval_id}` not found"
                                    )),
                                )),
                            };
                        }
                        ControlCommand::RequestOrchestrate { .. } => {
                            let mut out = BTreeMap::new();
                            out.insert("allow_orchestrate".into(), JsonValue::Bool(true));
                            out.insert(
                                "status".into(),
                                JsonValue::String("already_enabled".into()),
                            );
                            return Some(jsonrpc_result_line(
                                response_id,
                                wrap_mcp_tool_success(JsonValue::Object(out)),
                            ));
                        }
                        other => {
                            return self.dispatch_mcp_command(response_id, other);
                        }
                    }
                }
                self.dispatch_mcp_command(response_id, command)
            }
            other => Some(jsonrpc_error_line(
                response_id,
                JSONRPC_METHOD_NOT_FOUND,
                &format!("unknown JSON-RPC method `{other}`"),
            )),
        }
    }

    fn dispatch_mcp_command(
        &mut self,
        response_id: JsonValue,
        command: ControlCommand,
    ) -> Option<String> {
        match self.backend.execute(command) {
            Ok(payload) => Some(jsonrpc_result_line(
                response_id,
                wrap_mcp_tool_success(payload),
            )),
            Err(
                err @ (ControlError::CapabilityDenied { .. } | ControlError::InvalidParams { .. }),
            ) => Some(jsonrpc_error_line(
                response_id,
                err.jsonrpc_code(),
                &err.to_string(),
            )),
            Err(err) => Some(jsonrpc_result_line(
                response_id,
                wrap_mcp_tool_error(&err.to_string()),
            )),
        }
    }
}

/// Closed set of health probe states returned by `control.sock` `"health"` and `owo-mux health` (`PROG-013`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HealthStatus {
    /// Desktop app is running and the GPUI UI heartbeat is within threshold.
    Ok,
    /// Desktop app socket is bound, but the GPUI UI heartbeat exceeded the stall threshold or timed out.
    UiStalled,
    /// No live OwO Mux desktop instance is listening on the target control socket.
    NotRunning,
    /// Control socket health endpoint is not configured or not exposed by the target listener.
    Disabled,
    /// Health probe encountered an unsafe socket, invalid config, or protocol/I/O failure.
    Error,
}

impl HealthStatus {
    /// Lowercase machine-readable wire status emitted in JSON health responses (`PROG-012`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::UiStalled => "ui_stalled",
            Self::NotRunning => "not_running",
            Self::Disabled => "disabled",
            Self::Error => "error",
        }
    }

    /// Parses a lowercase wire health status string back into a typed `HealthStatus`.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ok" => Some(Self::Ok),
            "ui_stalled" => Some(Self::UiStalled),
            "not_running" => Some(Self::NotRunning),
            "disabled" => Some(Self::Disabled),
            "error" => Some(Self::Error),
            _ => None,
        }
    }

    /// Returns `true` only when the probed instance is healthy (`HealthStatus::Ok`).
    pub const fn is_healthy(self) -> bool {
        matches!(self, Self::Ok)
    }
}

/// Structured, read-only health snapshot returned over `control.sock` and printed by `owo-mux health` (`PROG-012`, `PROG-013`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthReport {
    /// Closed health state (`ok`, `ui_stalled`, `not_running`, `disabled`, or `error`).
    pub status: HealthStatus,
    /// Running desktop app PID when reported by a live listener.
    pub pid: Option<u32>,
    /// Resolved control Unix domain socket path probed.
    pub socket_path: String,
    /// Milliseconds elapsed since the last GPUI UI-loop heartbeat when known.
    pub heartbeat_age_ms: Option<u64>,
    /// Whether the live control socket has `orchestrate` tools enabled.
    pub allow_orchestrate: Option<bool>,
    /// OwO Mux crate version string.
    pub version: String,
    /// Advertised `owo-ctl` SemVer 2.0.0 wire protocol version when known.
    pub ctl_protocol_version: Option<String>,
    /// Optional human-readable diagnostic detail for non-`ok` states.
    pub detail: Option<String>,
    /// Main-thread passes the hang detector saw run past its threshold since launch, when known.
    pub ui_hang_count: Option<u64>,
}

impl HealthReport {
    /// Builds a diagnostic `HealthReport` for client-side or non-`ok` probe states (`not_running`,
    /// `disabled`, `ui_stalled`, or `error`) with a human-readable `detail` message.
    pub fn with_detail(status: HealthStatus, socket_path: String, detail: String) -> Self {
        Self {
            status,
            pid: None,
            socket_path,
            heartbeat_age_ms: None,
            allow_orchestrate: None,
            version: env!("CARGO_PKG_VERSION").to_string(),
            ctl_protocol_version: Some(OWO_CTL_PROTOCOL_SEMVER.to_string()),
            detail: Some(detail),
            ui_hang_count: None,
        }
    }

    /// Serializes this `HealthReport` to a deterministic JSON object.
    pub fn to_json(&self) -> JsonValue {
        let mut obj = BTreeMap::new();
        obj.insert(
            "status".into(),
            JsonValue::String(self.status.as_str().into()),
        );
        if let Some(pid) = self.pid {
            obj.insert("pid".into(), JsonValue::Integer(i64::from(pid)));
        }
        obj.insert(
            "socket_path".into(),
            JsonValue::String(self.socket_path.clone()),
        );
        if let Some(age_ms) = self.heartbeat_age_ms {
            // Clamp age telemetry at i64::MAX (~292 million years) because JsonValue::Integer is signed (`PROG-072`).
            obj.insert(
                "heartbeat_age_ms".into(),
                JsonValue::Integer(i64::try_from(age_ms).unwrap_or(i64::MAX)),
            );
        }
        if let Some(allow_orchestrate) = self.allow_orchestrate {
            obj.insert(
                "allow_orchestrate".into(),
                JsonValue::Bool(allow_orchestrate),
            );
        }
        obj.insert("version".into(), JsonValue::String(self.version.clone()));
        if let Some(ctl_protocol_version) = &self.ctl_protocol_version {
            obj.insert(
                "ctl_protocol_version".into(),
                JsonValue::String(ctl_protocol_version.clone()),
            );
        }
        if let Some(detail) = &self.detail {
            obj.insert("detail".into(), JsonValue::String(detail.clone()));
        }
        if let Some(count) = self.ui_hang_count {
            obj.insert(
                "ui_hang_count".into(),
                JsonValue::Integer(i64::try_from(count).unwrap_or(i64::MAX)),
            );
        }
        JsonValue::Object(obj)
    }

    /// Parses and validates a `HealthReport` from a JSON object returned by `control.sock`.
    pub fn from_json(value: &JsonValue) -> Result<Self, ControlError> {
        let Some(obj) = value.as_object() else {
            return Err(ControlError::ParseError(
                "health result must be a JSON object".into(),
            ));
        };
        let raw_status = obj
            .get("status")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| {
                ControlError::ParseError("health result missing string `status`".into())
            })?;
        let status = HealthStatus::parse(raw_status).ok_or_else(|| {
            ControlError::ParseError(format!("unknown health status `{raw_status}`"))
        })?;
        let socket_path = obj
            .get("socket_path")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| {
                ControlError::ParseError("health result missing string `socket_path`".into())
            })?
            .to_string();
        let version = obj
            .get("version")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| {
                ControlError::ParseError("health result missing string `version`".into())
            })?
            .to_string();
        let pid = match obj.get("pid") {
            None | Some(JsonValue::Null) => None,
            Some(val) => {
                let raw = val.as_u64().ok_or_else(|| {
                    ControlError::ParseError(
                        "health result `pid` must be an unsigned integer".into(),
                    )
                })?;
                let parsed = u32::try_from(raw).map_err(|_| {
                    ControlError::ParseError("health result `pid` exceeds u32 range".into())
                })?;
                Some(parsed)
            }
        };
        let heartbeat_age_ms = match obj.get("heartbeat_age_ms") {
            None | Some(JsonValue::Null) => None,
            Some(val) => {
                let raw = val.as_u64().ok_or_else(|| {
                    ControlError::ParseError(
                        "health result `heartbeat_age_ms` must be an unsigned integer".into(),
                    )
                })?;
                Some(raw)
            }
        };
        let allow_orchestrate = match obj.get("allow_orchestrate") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::Bool(flag)) => Some(*flag),
            Some(_) => {
                return Err(ControlError::ParseError(
                    "health result `allow_orchestrate` must be a boolean".into(),
                ));
            }
        };
        let detail = match obj.get("detail") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(text)) => Some(text.clone()),
            Some(_) => {
                return Err(ControlError::ParseError(
                    "health result `detail` must be a string".into(),
                ));
            }
        };
        let ctl_protocol_version = match obj.get("ctl_protocol_version") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(text)) => Some(text.clone()),
            Some(_) => {
                return Err(ControlError::ParseError(
                    "health result `ctl_protocol_version` must be a string".into(),
                ));
            }
        };
        let ui_hang_count = match obj.get("ui_hang_count") {
            None | Some(JsonValue::Null) => None,
            Some(val) => Some(val.as_u64().ok_or_else(|| {
                ControlError::ParseError(
                    "health result `ui_hang_count` must be an unsigned integer".into(),
                )
            })?),
        };
        Ok(Self {
            status,
            pid,
            socket_path,
            heartbeat_age_ms,
            allow_orchestrate,
            version,
            ctl_protocol_version,
            detail,
            ui_hang_count,
        })
    }
}

/// Returns the current wall-clock Unix epoch timestamp in milliseconds, clamped to `u64::MAX`.
pub fn current_epoch_ms() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis());
    // Clamp epoch milliseconds to u64::MAX (~584 million years) so timestamps never overflow (`PROG-072`).
    u64::try_from(millis).unwrap_or(u64::MAX)
}

/// Pure UI-loop heartbeat watchdog evaluator (`RULE-024`, `PROG-039`, `PROG-013`).
///
/// Returns `(HealthStatus::Ok, Some(age_ms))` when `last_heartbeat_epoch_ms` is present and
/// `age_ms <= stall_threshold_ms`, and `HealthStatus::UiStalled` when missing or strictly older.
pub fn evaluate_ui_heartbeat(
    last_heartbeat_epoch_ms: Option<u64>,
    now_epoch_ms: u64,
    stall_threshold_ms: u64,
) -> (HealthStatus, Option<u64>) {
    let Some(last_beat) = last_heartbeat_epoch_ms else {
        return (HealthStatus::UiStalled, None);
    };
    // saturating_sub - guard against NTP or manual wall-clock steps moving backwards.
    let age_ms = now_epoch_ms.saturating_sub(last_beat);
    let status = if age_ms <= stall_threshold_ms {
        HealthStatus::Ok
    } else {
        HealthStatus::UiStalled
    };
    (status, Some(age_ms))
}

/// Lock-free GPUI main-thread heartbeat tracker shared between `CockpitShell`'s UI loop and
/// the `control.sock` client thread (`PROG-013`, `PROG-077`).
///
/// Tracks presence explicitly with `has_beat: AtomicBool` so `0` is never overloaded as a magic
/// sentinel (`PROG-055`). `record_beat` writes `last_beat_epoch_ms` before setting `has_beat`
/// (`Release`), and `last_beat_epoch_ms` reads `has_beat` (`Acquire`) before reading the timestamp.
#[derive(Debug)]
pub struct UiHeartbeat {
    /// Explicit presence bit distinguishing "never beaten" from any numeric timestamp.
    has_beat: AtomicBool,
    /// Last recorded Unix epoch millisecond written with `Release` ordering before `has_beat`.
    last_beat_epoch_ms: AtomicU64,
    /// Maximum tolerated milliseconds since the last beat before health reports a UI stall.
    stall_threshold_ms: u64,
    /// Main-thread hangs counted by the app's hang detector since launch.
    ui_hang_count: AtomicU64,
}

impl UiHeartbeat {
    /// Constructs a `UiHeartbeat` with an explicit initial beat and stall threshold in milliseconds.
    pub const fn new(initial_epoch_ms: Option<u64>, stall_threshold_ms: u64) -> Self {
        match initial_epoch_ms {
            Some(ms) => Self {
                has_beat: AtomicBool::new(true),
                last_beat_epoch_ms: AtomicU64::new(ms),
                stall_threshold_ms,
                ui_hang_count: AtomicU64::new(0),
            },
            None => Self {
                has_beat: AtomicBool::new(false),
                last_beat_epoch_ms: AtomicU64::new(0),
                stall_threshold_ms,
                ui_hang_count: AtomicU64::new(0),
            },
        }
    }

    /// Constructs a `UiHeartbeat` initialized to `current_epoch_ms()` with `DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS`.
    pub fn new_now() -> Self {
        Self::new(
            Some(current_epoch_ms()),
            DEFAULT_UI_HEARTBEAT_STALL_THRESHOLD_MS,
        )
    }

    /// Records a UI-loop heartbeat timestamp in epoch milliseconds without taking any lock.
    pub fn record_beat(&self, epoch_ms: u64) {
        self.last_beat_epoch_ms.store(epoch_ms, Ordering::Release);
        self.has_beat.store(true, Ordering::Release);
    }

    /// Records the current wall-clock epoch millisecond timestamp as the latest UI-loop heartbeat.
    pub fn record_now(&self) {
        self.record_beat(current_epoch_ms());
    }

    /// Counts one main-thread hang reported by the app's hang detector.
    pub fn record_ui_hang(&self) {
        self.ui_hang_count.fetch_add(1, Ordering::Relaxed);
    }

    /// Reads the latest recorded heartbeat epoch millisecond timestamp, or `None` if never recorded.
    pub fn last_beat_epoch_ms(&self) -> Option<u64> {
        if !self.has_beat.load(Ordering::Acquire) {
            return None;
        }
        Some(self.last_beat_epoch_ms.load(Ordering::Acquire))
    }

    /// Evaluates a read-only `HealthReport` at an explicit `now_epoch_ms` value seam (`PROG-039`).
    pub fn snapshot_at(
        &self,
        now_epoch_ms: u64,
        pid: u32,
        socket_path: &Path,
        allow_orchestrate: bool,
    ) -> HealthReport {
        let (status, heartbeat_age_ms) = evaluate_ui_heartbeat(
            self.last_beat_epoch_ms(),
            now_epoch_ms,
            self.stall_threshold_ms,
        );
        HealthReport {
            status,
            pid: Some(pid),
            socket_path: socket_path.display().to_string(),
            heartbeat_age_ms,
            allow_orchestrate: Some(allow_orchestrate),
            version: env!("CARGO_PKG_VERSION").to_string(),
            ctl_protocol_version: Some(OWO_CTL_PROTOCOL_SEMVER.to_string()),
            detail: None,
            ui_hang_count: Some(self.ui_hang_count.load(Ordering::Relaxed)),
        }
    }

    /// Evaluates a read-only `HealthReport` using `current_epoch_ms()`.
    pub fn snapshot_now(
        &self,
        pid: u32,
        socket_path: &Path,
        allow_orchestrate: bool,
    ) -> HealthReport {
        self.snapshot_at(current_epoch_ms(), pid, socket_path, allow_orchestrate)
    }
}

/// Handles one JSON-RPC 2.0 request arriving directly on the `0o600` Unix control socket,
/// supporting Pillar 5 `prompt-user` Micro-Approval Card staging via `approvals` and `on_card_staged`.
#[allow(clippy::too_many_arguments)]
pub fn handle_control_socket_line_with_approvals<F, H, A>(
    line: &str,
    policy: McpPolicy,
    peer_origin: ControlPeerOrigin,
    peer_session_id: Option<SessionId>,
    approvals: &Mutex<McpApprovalQueue>,
    mut on_card_staged: A,
    mut health: H,
    mut dispatch: F,
) -> String
where
    F: FnMut(ControlCommand) -> Result<JsonValue, ControlError>,
    H: FnMut() -> JsonValue,
    A: FnMut(&StagedApprovalCard),
{
    handle_control_socket_line_inner(
        line,
        policy,
        peer_origin,
        peer_session_id,
        None,
        None,
        Some(approvals),
        Some(&mut on_card_staged),
        Some(&mut health),
        &mut dispatch,
    )
}

/// Handles one JSON-RPC 2.0 request arriving on `control.sock`, supporting `prompt-user`
/// Micro-Approval Cards plus secondary `window_key` external-app target & parent-PID lookups
/// for `InsidePty` peer authorization.
#[allow(clippy::too_many_arguments)]
pub fn handle_control_socket_line_with_approvals_and_targets<F, H, A, T, P>(
    line: &str,
    policy: McpPolicy,
    peer_origin: ControlPeerOrigin,
    peer_session_id: Option<SessionId>,
    mut target_lookup: T,
    mut parent_pid_lookup: P,
    approvals: &Mutex<McpApprovalQueue>,
    mut on_card_staged: A,
    mut health: H,
    mut dispatch: F,
) -> String
where
    F: FnMut(ControlCommand) -> Result<JsonValue, ControlError>,
    H: FnMut() -> JsonValue,
    A: FnMut(&StagedApprovalCard),
    T: FnMut(SessionId) -> Option<ExternalAppTarget>,
    P: FnMut(u32) -> Option<u32>,
{
    handle_control_socket_line_inner(
        line,
        policy,
        peer_origin,
        peer_session_id,
        Some(&mut target_lookup),
        Some(&mut parent_pid_lookup),
        Some(approvals),
        Some(&mut on_card_staged),
        Some(&mut health),
        &mut dispatch,
    )
}

/// Handles one JSON-RPC 2.0 request arriving directly on the `0o600` Unix control socket,
/// delegating `"health"` to `health`, enforcing PTY-ancestry `McpPolicy` restrictions on `"ctl/call"`,
/// and enforcing fail-closed peer session ownership on adoption/release/status mutations.
pub fn handle_control_socket_line_with_health_origin_and_session<F, H>(
    line: &str,
    policy: McpPolicy,
    peer_origin: ControlPeerOrigin,
    peer_session_id: Option<SessionId>,
    mut health: H,
    mut dispatch: F,
) -> String
where
    F: FnMut(ControlCommand) -> Result<JsonValue, ControlError>,
    H: FnMut() -> JsonValue,
{
    handle_control_socket_line_inner(
        line,
        policy,
        peer_origin,
        peer_session_id,
        None,
        None,
        None,
        None,
        Some(&mut health),
        &mut dispatch,
    )
}

/// Handles one JSON-RPC 2.0 request arriving directly on the `0o600` Unix control socket,
/// delegating `"health"` to the non-blocking `health` callback without touching `dispatch`
/// and enforcing PTY-ancestry `McpPolicy` restrictions on `"ctl/call"` according to `peer_origin`.
pub fn handle_control_socket_line_with_health_and_origin<F, H>(
    line: &str,
    policy: McpPolicy,
    peer_origin: ControlPeerOrigin,
    mut health: H,
    mut dispatch: F,
) -> String
where
    F: FnMut(ControlCommand) -> Result<JsonValue, ControlError>,
    H: FnMut() -> JsonValue,
{
    handle_control_socket_line_inner(
        line,
        policy,
        peer_origin,
        None,
        None,
        None,
        None,
        None,
        Some(&mut health),
        &mut dispatch,
    )
}

/// Handles one JSON-RPC 2.0 request arriving directly on the `0o600` Unix control socket,
/// delegating `"health"` to the non-blocking `health` callback without touching `dispatch`.
///
/// `"tools/call"` shares `parse_and_evaluate_tool_call` with `McpServer` (`RULE-027`) so MCP
/// callers (`owo-mux mcp`) remain strictly fail-closed under `policy`. Assumes `ControlPeerOrigin::External`
/// for callers without socket peer metadata; live Unix socket listeners must use
/// `handle_control_socket_line_with_health_and_origin`.
pub fn handle_control_socket_line_with_health<F, H>(
    line: &str,
    policy: McpPolicy,
    mut health: H,
    mut dispatch: F,
) -> String
where
    F: FnMut(ControlCommand) -> Result<JsonValue, ControlError>,
    H: FnMut() -> JsonValue,
{
    handle_control_socket_line_inner(
        line,
        policy,
        ControlPeerOrigin::External,
        None,
        None,
        None,
        None,
        None,
        Some(&mut health),
        &mut dispatch,
    )
}

/// Handles one JSON-RPC 2.0 `tools/list`, `tools/call`, or `ctl/call` request arriving directly on the `0o600`
/// Unix control socket without a health provider (replies `-32601` to `"health"`).
pub fn handle_control_socket_line<F>(line: &str, policy: McpPolicy, mut dispatch: F) -> String
where
    F: FnMut(ControlCommand) -> Result<JsonValue, ControlError>,
{
    handle_control_socket_line_inner(
        line,
        policy,
        ControlPeerOrigin::External,
        None,
        None,
        None,
        None,
        None,
        None,
        &mut dispatch,
    )
}

/// Resolves the target `ExternalAppTarget` for commands subject to secondary-window peer authorization.
fn lookup_command_target_external_app(
    command: &ControlCommand,
    target_lookup: &mut Option<&mut dyn FnMut(SessionId) -> Option<ExternalAppTarget>>,
) -> Option<ExternalAppTarget> {
    let session_id = match command {
        ControlCommand::ReleaseExternalAppSession { session_id }
        | ControlCommand::SetSessionStatus { session_id, .. } => *session_id,
        _ => return None,
    };
    target_lookup.as_mut().and_then(|lookup| lookup(session_id))
}

/// Dispatches one JSON-RPC 2.0 `control.sock` request line (`ping`, `health`, `tools/list`, `tools/call`, or `ctl/call`),
/// enforcing `policy` on `tools/call` and PTY-originated/unverified `ctl/call` requests.
#[allow(clippy::too_many_arguments)]
fn handle_control_socket_line_inner(
    line: &str,
    policy: McpPolicy,
    peer_origin: ControlPeerOrigin,
    peer_session_id: Option<SessionId>,
    mut target_lookup: Option<&mut dyn FnMut(SessionId) -> Option<ExternalAppTarget>>,
    mut parent_pid_lookup: Option<&mut dyn FnMut(u32) -> Option<u32>>,
    approvals: Option<&Mutex<McpApprovalQueue>>,
    on_card_staged: Option<&mut dyn FnMut(&StagedApprovalCard)>,
    health: Option<&mut dyn FnMut() -> JsonValue>,
    dispatch: &mut dyn FnMut(ControlCommand) -> Result<JsonValue, ControlError>,
) -> String {
    let envelope = match parse_jsonrpc_envelope(line) {
        Ok(envelope) => envelope,
        Err((error_id, err)) => {
            return jsonrpc_error_line(error_id, err.jsonrpc_code(), &err.to_string());
        }
    };
    let response_id = envelope.id.unwrap_or(JsonValue::Null);

    let effective_policy = effective_policy_for_peer(policy, peer_origin);
    match envelope.method.as_str() {
        "ping" => jsonrpc_result_line(response_id, JsonValue::Object(BTreeMap::new())),
        "service/describe" => jsonrpc_result_line(
            response_id,
            build_service_describe_result(
                env!("CARGO_PKG_VERSION"),
                std::process::id(),
                CANONICAL_DIRECT_SOCKET_DISPLAY,
            ),
        ),
        "health" => match health {
            Some(provider) => jsonrpc_result_line(response_id, provider()),
            None => jsonrpc_error_line(
                response_id,
                JSONRPC_METHOD_NOT_FOUND,
                "unsupported control socket method `health`",
            ),
        },
        "tools/list" => jsonrpc_result_line(response_id, build_tools_list_result(effective_policy)),
        "tools/call" => {
            let (command, decision) =
                match parse_and_evaluate_tool_call(&envelope.params, effective_policy) {
                    Ok(evaluated) => evaluated,
                    Err(err) => {
                        return jsonrpc_error_line(
                            response_id,
                            err.jsonrpc_code(),
                            &err.to_string(),
                        );
                    }
                };
            let target_ext = lookup_command_target_external_app(&command, &mut target_lookup);
            if let Err(err) = authorize_command_for_peer_with_target(
                &command,
                peer_origin,
                peer_session_id,
                effective_policy.deny_pty_descendants,
                target_ext.as_ref(),
                |pid| parent_pid_lookup.as_mut().and_then(|lookup| lookup(pid)),
            ) {
                return jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
            }
            if effective_policy.deny_pty_descendants
                && peer_origin.enforces_orchestrate_policy()
                && command.tier() == CapabilityTier::Orchestrate
                && decision == McpPolicyDecision::Allow
            {
                let err = ctl_orchestrate_denied_error(
                    &command.mcp_tool_name(),
                    command.tier(),
                    peer_origin,
                );
                return jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
            }
            if decision == McpPolicyDecision::PromptUser {
                return stage_prompt_user_response(response_id, command, approvals, on_card_staged);
            }
            dispatch_authorized_command(response_id, command, approvals, dispatch)
        }
        "ctl/call" => {
            let (command, decision) =
                match parse_and_authorize_ctl_call(&envelope.params, effective_policy, peer_origin)
                {
                    Ok(evaluated) => evaluated,
                    Err(err) => {
                        return jsonrpc_error_line(
                            response_id,
                            err.jsonrpc_code(),
                            &err.to_string(),
                        );
                    }
                };
            let target_ext = lookup_command_target_external_app(&command, &mut target_lookup);
            if let Err(err) = authorize_command_for_peer_with_target(
                &command,
                peer_origin,
                peer_session_id,
                effective_policy.deny_pty_descendants,
                target_ext.as_ref(),
                |pid| parent_pid_lookup.as_mut().and_then(|lookup| lookup(pid)),
            ) {
                return jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
            }
            if decision == McpPolicyDecision::PromptUser {
                return stage_prompt_user_response(response_id, command, approvals, on_card_staged);
            }
            dispatch_authorized_command(response_id, command, approvals, dispatch)
        }
        other => jsonrpc_error_line(
            response_id,
            JSONRPC_METHOD_NOT_FOUND,
            &format!("unsupported control socket method `{other}`"),
        ),
    }
}

/// Dispatches an already-authorized `ControlCommand` for both `tools/call` and `ctl/call`.
fn dispatch_authorized_command(
    response_id: JsonValue,
    command: ControlCommand,
    approvals: Option<&Mutex<McpApprovalQueue>>,
    dispatch: &mut dyn FnMut(ControlCommand) -> Result<JsonValue, ControlError>,
) -> String {
    match command {
        ControlCommand::GetApproval { approval_id } => {
            let Some(queue_mutex) = approvals else {
                return jsonrpc_error_line(
                    response_id,
                    JSONRPC_EXECUTION_ERROR,
                    "approval queue unavailable",
                );
            };
            let found = match queue_mutex.lock() {
                Ok(mut queue) => queue.get_at(&approval_id, current_epoch_ms()),
                Err(_) => {
                    return jsonrpc_error_line(
                        response_id,
                        JSONRPC_INTERNAL_ERROR,
                        "approval queue lock poisoned",
                    );
                }
            };
            match found {
                Some(card) => jsonrpc_result_line(response_id, card.to_status_payload()),
                None => jsonrpc_error_line(
                    response_id,
                    JSONRPC_EXECUTION_ERROR,
                    &format!("approval card `{approval_id}` not found"),
                ),
            }
        }
        ControlCommand::RequestOrchestrate { .. } => {
            let mut out = BTreeMap::new();
            out.insert("allow_orchestrate".into(), JsonValue::Bool(true));
            out.insert("status".into(), JsonValue::String("already_enabled".into()));
            jsonrpc_result_line(response_id, JsonValue::Object(out))
        }
        other => match dispatch(other) {
            Ok(payload) => jsonrpc_result_line(response_id, payload),
            Err(err) => jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string()),
        },
    }
}

/// Stages a `prompt-user` Pillar 5 Micro-Approval Card into `approvals` and notifies `on_card_staged`,
/// failing closed with `ControlError::CapabilityDenied` if no approval queue is attached.
fn stage_prompt_user_response(
    response_id: JsonValue,
    command: ControlCommand,
    approvals: Option<&Mutex<McpApprovalQueue>>,
    on_card_staged: Option<&mut dyn FnMut(&StagedApprovalCard)>,
) -> String {
    let Some(queue_mutex) = approvals else {
        let err = ControlError::CapabilityDenied {
            tool: command.mcp_tool_name(),
            tier: command.tier(),
            reason: "prompt-user approval staging is unavailable on this listener (fail-closed)"
                .into(),
        };
        return jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
    };
    let staged = match queue_mutex.lock() {
        Ok(mut queue) => queue.stage_command(command),
        Err(_) => {
            return jsonrpc_error_line(
                response_id,
                JSONRPC_INTERNAL_ERROR,
                "approval queue lock poisoned",
            );
        }
    };
    match staged {
        Ok(card) => {
            if let Some(callback) = on_card_staged {
                callback(&card);
            }
            jsonrpc_result_line(response_id, card.to_prompt_user_payload())
        }
        Err(err) => jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string()),
    }
}

/// Builds a compact JSON-RPC 2.0 `"health"` request line for `owo-mux health`.
pub fn encode_control_health_request(id: i64) -> String {
    let mut req = BTreeMap::new();
    req.insert("jsonrpc".into(), JsonValue::String("2.0".into()));
    req.insert("id".into(), JsonValue::Integer(id));
    req.insert("method".into(), JsonValue::String("health".into()));
    JsonValue::Object(req).to_json_string()
}

/// Decoded payload of a JSON-RPC 2.0 `control.sock` reply (`RULE-027`).
enum JsonRpcResponsePayload {
    /// Successful `"result"` value paired with the matching request ID.
    Result(JsonValue),
    /// Structured JSON-RPC 2.0 `"error"` object returned by the listener.
    Error {
        /// Numeric JSON-RPC or OwO Mux error code.
        code: i64,
        /// Human-readable error diagnostic from the listener.
        message: String,
    },
}

/// Parses and validates a JSON-RPC 2.0 `control.sock` response line, verifying `"jsonrpc": "2.0"`
/// and matching `expected_id` on success or returning `ControlError::ParseError` on malformed replies.
fn decode_jsonrpc_response_envelope(
    expected_id: i64,
    line: &str,
) -> Result<JsonRpcResponsePayload, ControlError> {
    let parsed = parse_json(line.trim())?;
    let Some(obj) = parsed.as_object() else {
        return Err(ControlError::ParseError(
            "control socket response must be a JSON object".into(),
        ));
    };
    if obj.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0") {
        return Err(ControlError::ParseError(
            "control socket response missing `jsonrpc: \"2.0\"`".into(),
        ));
    }
    if let Some(error_obj) = obj.get("error").and_then(JsonValue::as_object) {
        let code = error_obj
            .get("code")
            .and_then(JsonValue::as_i64)
            .unwrap_or(JSONRPC_INTERNAL_ERROR);
        let message = error_obj
            .get("message")
            .and_then(JsonValue::as_str)
            .unwrap_or("control socket error")
            .to_string();
        return Ok(JsonRpcResponsePayload::Error { code, message });
    }
    if obj.get("id").and_then(JsonValue::as_i64) != Some(expected_id) {
        return Err(ControlError::ParseError(format!(
            "control socket response id did not match expected request id {expected_id}"
        )));
    }
    let result = obj.get("result").cloned().ok_or_else(|| {
        ControlError::ParseError("control socket response missing `result`".into())
    })?;
    Ok(JsonRpcResponsePayload::Result(result))
}

/// Parses and validates a JSON-RPC 2.0 `"health"` response line returned by `UnixControlListener`.
pub fn decode_control_health_response(
    expected_id: i64,
    line: &str,
) -> Result<HealthReport, ControlError> {
    match decode_jsonrpc_response_envelope(expected_id, line)? {
        JsonRpcResponsePayload::Result(result) => HealthReport::from_json(&result),
        JsonRpcResponsePayload::Error { code, message } => Err(match code {
            JSONRPC_METHOD_NOT_FOUND => ControlError::MethodNotFound(message),
            _ => ControlError::ExecutionFailed(message),
        }),
    }
}

/// Builds a compact JSON-RPC 2.0 `tools/call` request line for `UnixControlClient` (MCP proxy path).
pub fn encode_control_socket_request(id: i64, command: &ControlCommand) -> String {
    encode_control_method_request("tools/call", id, command)
}

/// Builds a compact JSON-RPC 2.0 `ctl/call` request line for `owo-mux ctl` over `control.sock`.
pub fn encode_control_ctl_request(id: i64, command: &ControlCommand) -> String {
    encode_control_method_request("ctl/call", id, command)
}

/// Maximum decoded byte length accepted for a single `ctl/pty_stream_attach` `output` or `stdin` NDJSON frame (`PROG-051`).
pub const MAX_PTY_STREAM_FRAME_BYTES: usize = 65_536;

/// Requested attachment mode for `ctl/pty_stream_attach` over `mux/control.sock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PtyStreamMode {
    /// Read-only PTY output/resize stream (`stdin` frames are hard-rejected).
    Watch,
    /// Interactive PTY stream (`stdin` frames are forwarded to `write_input`).
    Drive,
}

impl PtyStreamMode {
    /// Lowercase wire identifier used in JSON-RPC requests and Pillar 5 approval grants.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Watch => "watch",
            Self::Drive => "drive",
        }
    }

    /// Parses `"watch"` or `"drive"` into a `PtyStreamMode`.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "watch" => Some(Self::Watch),
            "drive" => Some(Self::Drive),
            _ => None,
        }
    }
}

/// Validated `ctl/pty_stream_attach` request parameters parsed purely from a `control.sock` JSON-RPC line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyStreamAttachRequest {
    /// Target Session identifier whose PTY stream will be attached.
    pub session_id: SessionId,
    /// Requested attachment mode (`Watch` or `Drive`).
    pub mode: PtyStreamMode,
    /// Single-use Pillar 5 approval token (`apr_<32 lowercase hex>`) scoped to `(session_id, mode)`.
    pub approval_id: String,
    /// Optional bounded, sanitized peer display label for UI chrome.
    pub peer_label: Option<String>,
}

/// Bidirectional NDJSON frame exchanged after a `ctl/pty_stream_attach` connection upgrades.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PtyStreamFrame {
    /// Host -> peer PTY output bytes from the bounded non-blocking tap (base64 on the wire).
    Output {
        /// Raw PTY output bytes.
        bytes: Vec<u8>,
    },
    /// Host -> peer initial `(cols, rows)` on attach and subsequent host-owned resize events.
    Resize {
        /// Terminal columns (`>= 1`).
        cols: u16,
        /// Terminal rows (`>= 1`).
        rows: u16,
    },
    /// Peer -> host terminal input bytes (hard-rejected in `Watch` mode; forwarded in `Drive` mode).
    Stdin {
        /// Raw terminal input bytes.
        bytes: Vec<u8>,
    },
    /// Host -> peer structured protocol, authorization, or backpressure error frame.
    Error {
        /// Machine-readable error code (for example `"stdin_forbidden"`, `"resize_forbidden"`, `"backpressure"`).
        code: String,
        /// Human-readable error detail.
        message: String,
    },
}

impl PtyStreamFrame {
    /// Encodes this frame as a compact single-line JSON object suitable for NDJSON streaming.
    pub fn to_json(&self) -> JsonValue {
        let mut obj = BTreeMap::new();
        match self {
            Self::Output { bytes } => {
                obj.insert("type".into(), JsonValue::String("output".into()));
                obj.insert("data".into(), JsonValue::String(encode_base64(bytes)));
            }
            Self::Resize { cols, rows } => {
                obj.insert("type".into(), JsonValue::String("resize".into()));
                obj.insert("cols".into(), JsonValue::Integer(i64::from(*cols)));
                obj.insert("rows".into(), JsonValue::Integer(i64::from(*rows)));
            }
            Self::Stdin { bytes } => {
                obj.insert("type".into(), JsonValue::String("stdin".into()));
                obj.insert("data".into(), JsonValue::String(encode_base64(bytes)));
            }
            Self::Error { code, message } => {
                obj.insert("type".into(), JsonValue::String("error".into()));
                obj.insert("code".into(), JsonValue::String(code.clone()));
                obj.insert("message".into(), JsonValue::String(message.clone()));
            }
        }
        JsonValue::Object(obj)
    }

    /// Encodes this frame as a single compact NDJSON line (without trailing newline).
    pub fn to_ndjson_line(&self) -> String {
        self.to_json().to_json_string()
    }
}

/// Builds a compact JSON-RPC 2.0 `ctl/pty_stream_attach` streaming upgrade request line for `mux/control.sock`.
pub fn encode_control_pty_stream_attach_request(
    id: i64,
    request: &PtyStreamAttachRequest,
) -> String {
    let mut params = BTreeMap::new();
    params.insert("session_id".into(), session_id_to_json(request.session_id));
    params.insert(
        "mode".into(),
        JsonValue::String(request.mode.as_str().into()),
    );
    params.insert(
        "approval_id".into(),
        JsonValue::String(request.approval_id.clone()),
    );
    if let Some(label) = &request.peer_label {
        params.insert("peer_label".into(), JsonValue::String(label.clone()));
    }

    let mut req = BTreeMap::new();
    req.insert("jsonrpc".into(), JsonValue::String("2.0".into()));
    req.insert("id".into(), JsonValue::Integer(id));
    req.insert(
        "method".into(),
        JsonValue::String("ctl/pty_stream_attach".into()),
    );
    req.insert("params".into(), JsonValue::Object(params));
    JsonValue::Object(req).to_json_string()
}

/// Inspects a raw `control.sock` JSON-RPC line and returns `Some(...)` only when `method == "ctl/pty_stream_attach"`.
pub fn parse_control_pty_stream_attach_request(
    line: &str,
) -> Option<Result<(JsonValue, PtyStreamAttachRequest), (JsonValue, ControlError)>> {
    let envelope = match parse_jsonrpc_envelope(line.trim()) {
        Ok(env) => env,
        Err(_) => return None,
    };
    if envelope.method != "ctl/pty_stream_attach" {
        return None;
    }
    let response_id = envelope.id.unwrap_or(JsonValue::Null);
    let Some(args) = envelope.params.as_object() else {
        return Some(Err((
            response_id,
            ControlError::InvalidParams {
                tool: "pty_stream_attach".into(),
                message:
                    "params must be a JSON object with `session_id`, `mode`, and `approval_id`"
                        .into(),
            },
        )));
    };
    if let Err(err) = reject_unknown_keys(
        "pty_stream_attach",
        args,
        &["session_id", "mode", "approval_id", "peer_label"],
    ) {
        return Some(Err((response_id, err)));
    }
    let session_id = match require_session_id("pty_stream_attach", args) {
        Ok(id) => id,
        Err(err) => return Some(Err((response_id, err))),
    };
    let mode_raw = match require_non_empty_string("pty_stream_attach", args, "mode") {
        Ok(value) => value,
        Err(err) => return Some(Err((response_id, err))),
    };
    let Some(mode) = PtyStreamMode::parse(&mode_raw) else {
        return Some(Err((
            response_id,
            ControlError::InvalidParams {
                tool: "pty_stream_attach".into(),
                message: "mode must be \"watch\" or \"drive\"".into(),
            },
        )));
    };
    let approval_id = match require_non_empty_string("pty_stream_attach", args, "approval_id") {
        Ok(value) => value,
        Err(err) => return Some(Err((response_id, err))),
    };
    if !is_valid_approval_id(&approval_id) {
        return Some(Err((
            response_id,
            ControlError::InvalidParams {
                tool: "pty_stream_attach".into(),
                message: "approval_id must match apr_<32 lowercase hex>".into(),
            },
        )));
    }
    let peer_label = match args.get("peer_label") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::String(raw)) => SessionShareMode::sanitize_peer_label(raw),
        Some(_) => {
            return Some(Err((
                response_id,
                ControlError::InvalidParams {
                    tool: "pty_stream_attach".into(),
                    message: "peer_label must be a string or null".into(),
                },
            )));
        }
    };
    Some(Ok((
        response_id,
        PtyStreamAttachRequest {
            session_id,
            mode,
            approval_id,
            peer_label,
        },
    )))
}

/// Parses a single NDJSON `PtyStreamFrame` line (`output`, `resize`, `stdin`, or `error`) purely without I/O.
pub fn parse_pty_stream_frame(line: &str) -> Result<PtyStreamFrame, ControlError> {
    let value = parse_json(line.trim())?;
    let Some(obj) = value.as_object() else {
        return Err(ControlError::InvalidParams {
            tool: "pty_stream_attach".into(),
            message: "stream frame must be a JSON object".into(),
        });
    };
    let frame_type = require_non_empty_string("pty_stream_attach", obj, "type")?;
    match frame_type.as_str() {
        "output" => {
            reject_unknown_keys("pty_stream_attach", obj, &["type", "data"])?;
            let encoded = match obj.get("data") {
                Some(JsonValue::String(s)) => s.as_str(),
                _ => {
                    return Err(ControlError::InvalidParams {
                        tool: "pty_stream_attach".into(),
                        message: "output frame requires string `data`".into(),
                    });
                }
            };
            let bytes = decode_base64_bounded(encoded, MAX_PTY_STREAM_FRAME_BYTES, false).map_err(
                |message| ControlError::InvalidParams {
                    tool: "pty_stream_attach".into(),
                    message,
                },
            )?;
            Ok(PtyStreamFrame::Output { bytes })
        }
        "resize" => {
            reject_unknown_keys("pty_stream_attach", obj, &["type", "cols", "rows"])?;
            let cols = require_positive_u16("pty_stream_attach", obj, "cols")?;
            let rows = require_positive_u16("pty_stream_attach", obj, "rows")?;
            Ok(PtyStreamFrame::Resize { cols, rows })
        }
        "stdin" => {
            reject_unknown_keys("pty_stream_attach", obj, &["type", "data"])?;
            let encoded = match obj.get("data") {
                Some(JsonValue::String(s)) => s.as_str(),
                _ => {
                    return Err(ControlError::InvalidParams {
                        tool: "pty_stream_attach".into(),
                        message: "stdin frame requires string `data`".into(),
                    });
                }
            };
            let bytes = decode_base64_bounded(encoded, MAX_PTY_STREAM_FRAME_BYTES, false).map_err(
                |message| ControlError::InvalidParams {
                    tool: "pty_stream_attach".into(),
                    message,
                },
            )?;
            Ok(PtyStreamFrame::Stdin { bytes })
        }
        "error" => {
            reject_unknown_keys("pty_stream_attach", obj, &["type", "code", "message"])?;
            let code = require_non_empty_string("pty_stream_attach", obj, "code")?;
            let message = require_non_empty_string("pty_stream_attach", obj, "message")?;
            Ok(PtyStreamFrame::Error { code, message })
        }
        other => Err(ControlError::InvalidParams {
            tool: "pty_stream_attach".into(),
            message: format!("unsupported stream frame type `{other}`"),
        }),
    }
}

/// Parses a required positive `u16` field (`1..=u16::MAX`) from a JSON object.
fn require_positive_u16(
    tool: &str,
    obj: &BTreeMap<String, JsonValue>,
    field: &str,
) -> Result<u16, ControlError> {
    let Some(JsonValue::Integer(value)) = obj.get(field) else {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("missing or non-integer `{field}`"),
        });
    };
    if *value < 1 || *value > i64::from(u16::MAX) {
        return Err(ControlError::InvalidParams {
            tool: tool.into(),
            message: format!("`{field}` must be between 1 and {}", u16::MAX),
        });
    }
    Ok(*value as u16)
}

/// Builds a compact JSON-RPC 2.0 `ctl/watch_stage` streaming subscription request line for `owo-mux ctl session watch-stage`.
pub fn encode_control_watch_stage_request(id: i64, session_id: SessionId) -> String {
    let mut params = BTreeMap::new();
    params.insert("session_id".into(), session_id_to_json(session_id));

    let mut req = BTreeMap::new();
    req.insert("jsonrpc".into(), JsonValue::String("2.0".into()));
    req.insert("id".into(), JsonValue::Integer(id));
    req.insert("method".into(), JsonValue::String("ctl/watch_stage".into()));
    req.insert("params".into(), JsonValue::Object(params));
    JsonValue::Object(req).to_json_string()
}

/// Inspects a raw `control.sock` JSON-RPC line and returns `Some(...)` only when `method == "ctl/watch_stage"`.
pub fn parse_control_watch_stage_request(
    line: &str,
) -> Option<Result<(JsonValue, SessionId), (JsonValue, ControlError)>> {
    let envelope = match parse_jsonrpc_envelope(line.trim()) {
        Ok(env) => env,
        Err(_) => return None,
    };
    if envelope.method != "ctl/watch_stage" {
        return None;
    }
    let response_id = envelope.id.unwrap_or(JsonValue::Null);
    let Some(args) = envelope.params.as_object() else {
        return Some(Err((
            response_id,
            ControlError::InvalidParams {
                tool: "watch_stage".into(),
                message: "params must be a JSON object with `session_id`".into(),
            },
        )));
    };
    if let Err(err) = reject_unknown_keys("watch_stage", args, &["session_id"]) {
        return Some(Err((response_id, err)));
    }
    match require_session_id("watch_stage", args) {
        Ok(session_id) => Some(Ok((response_id, session_id))),
        Err(err) => Some(Err((response_id, err))),
    }
}

/// Encodes a JSON-RPC 2.0 call request line targeting `method` with `command`'s wire parameters (`RULE-027`).
fn encode_control_method_request(method: &str, id: i64, command: &ControlCommand) -> String {
    let mut params = BTreeMap::new();
    let wire_name = if method == "tools/call" {
        command.mcp_tool_name()
    } else {
        command.tool_name().into()
    };
    params.insert("name".into(), JsonValue::String(wire_name));
    params.insert("arguments".into(), command.to_wire_params());

    let mut req = BTreeMap::new();
    req.insert("jsonrpc".into(), JsonValue::String("2.0".into()));
    req.insert("id".into(), JsonValue::Integer(id));
    req.insert("method".into(), JsonValue::String(method.into()));
    req.insert("params".into(), JsonValue::Object(params));
    JsonValue::Object(req).to_json_string()
}

/// Parses and validates a JSON-RPC 2.0 response line returned by `UnixControlListener`.
pub fn decode_control_socket_response(
    expected_id: i64,
    tool_name: &str,
    tier: CapabilityTier,
    line: &str,
) -> Result<JsonValue, ControlError> {
    match decode_jsonrpc_response_envelope(expected_id, line)? {
        JsonRpcResponsePayload::Result(result) => Ok(result),
        JsonRpcResponsePayload::Error { code, message } => Err(match code {
            JSONRPC_CAPABILITY_DENIED => ControlError::CapabilityDenied {
                tool: tool_name.into(),
                tier,
                reason: message,
            },
            JSONRPC_INVALID_PARAMS => ControlError::InvalidParams {
                tool: tool_name.into(),
                message,
            },
            JSONRPC_METHOD_NOT_FOUND => ControlError::MethodNotFound(message),
            JSONRPC_PARSE_ERROR => ControlError::ParseError(message),
            JSONRPC_INVALID_REQUEST => ControlError::InvalidRequest(message),
            _ => ControlError::ExecutionFailed(message),
        }),
    }
}

/// Formats a compact, RFC 8259-escaped JSON-RPC 2.0 error response line.
pub fn jsonrpc_error_line(id: JsonValue, code: i64, message: &str) -> String {
    let mut err = BTreeMap::new();
    err.insert("code".into(), JsonValue::Integer(code));
    err.insert("message".into(), JsonValue::String(message.into()));

    let mut obj = BTreeMap::new();
    obj.insert("jsonrpc".into(), JsonValue::String("2.0".into()));
    obj.insert("id".into(), id);
    obj.insert("error".into(), JsonValue::Object(err));
    JsonValue::Object(obj).to_json_string()
}

/// Formats a compact JSON-RPC 2.0 success response line containing `id` and `result`.
fn jsonrpc_result_line(id: JsonValue, result: JsonValue) -> String {
    let mut obj = BTreeMap::new();
    obj.insert("jsonrpc".into(), JsonValue::String("2.0".into()));
    obj.insert("id".into(), id);
    obj.insert("result".into(), result);
    JsonValue::Object(obj).to_json_string()
}

/// Wraps a structured tool JSON payload inside the MCP `content` array with `isError: false`.
fn wrap_mcp_tool_success(payload: JsonValue) -> JsonValue {
    let text = payload.to_json_string();
    let mut item = BTreeMap::new();
    item.insert("type".into(), JsonValue::String("text".into()));
    item.insert("text".into(), JsonValue::String(text));

    let mut result = BTreeMap::new();
    result.insert(
        "content".into(),
        JsonValue::Array(vec![JsonValue::Object(item)]),
    );
    result.insert("isError".into(), JsonValue::Bool(false));
    JsonValue::Object(result)
}

/// Wraps an execution error message inside the MCP `content` array with `isError: true`.
fn wrap_mcp_tool_error(message: &str) -> JsonValue {
    let mut item = BTreeMap::new();
    item.insert("type".into(), JsonValue::String("text".into()));
    item.insert("text".into(), JsonValue::String(message.into()));

    let mut result = BTreeMap::new();
    result.insert(
        "content".into(),
        JsonValue::Array(vec![JsonValue::Object(item)]),
    );
    result.insert("isError".into(), JsonValue::Bool(true));
    JsonValue::Object(result)
}

/// Builds the MCP `initialize` result advertising `MCP_PROTOCOL_VERSION`, tool capability, and server version.
fn build_initialize_result() -> JsonValue {
    let mut tools_cap = BTreeMap::new();
    tools_cap.insert("listChanged".into(), JsonValue::Bool(false));

    let mut capabilities = BTreeMap::new();
    capabilities.insert("tools".into(), JsonValue::Object(tools_cap));

    let mut server_info = BTreeMap::new();
    server_info.insert("name".into(), JsonValue::String(MCP_SERVER_NAME.into()));
    server_info.insert(
        "version".into(),
        JsonValue::String(env!("CARGO_PKG_VERSION").into()),
    );

    let mut result = BTreeMap::new();
    result.insert(
        "protocolVersion".into(),
        JsonValue::String(MCP_PROTOCOL_VERSION.into()),
    );
    result.insert("capabilities".into(), JsonValue::Object(capabilities));
    result.insert("serverInfo".into(), JsonValue::Object(server_info));
    JsonValue::Object(result)
}

/// Serializes the read-only `get_recent_logs` RPC payload (`{ log_path, error_count, lines }`).
#[must_use]
pub fn build_recent_logs_payload(limit: Option<usize>, level: Option<LogLevel>) -> JsonValue {
    let effective_limit = limit.unwrap_or(50).min(RECENT_LOG_CAPACITY);
    let log_path = current_log_path()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let lines = recent_log_lines(effective_limit, level)
        .into_iter()
        .map(JsonValue::String)
        .collect();
    let mut payload = BTreeMap::new();
    payload.insert("log_path".into(), JsonValue::String(log_path));
    payload.insert(
        "error_count".into(),
        JsonValue::Integer(error_count().min(i64::MAX as u64) as i64),
    );
    payload.insert("lines".into(), JsonValue::Array(lines));
    JsonValue::Object(payload)
}

/// Builds the MCP `tools/list` catalog with canonical `owo_mux_<action>` wire names filtered by `policy`.
fn build_tools_list_result(policy: McpPolicy) -> JsonValue {
    if policy.tier == McpPolicyTier::Off {
        let mut result = BTreeMap::new();
        result.insert("tools".into(), JsonValue::Array(Vec::new()));
        return JsonValue::Object(result);
    }
    let mut tools = vec![
        tool_descriptor(
            "get_state",
            "Inspect the complete live cockpit state (Hosts + connection status, tmux_hosts_synced readiness, Sessions, Panels, layout, theme, settings, UI overlays, macOS window_ids, Keep Alive, active Artifact/WASM, Tickets + filter + Dispatch launcher, and last_error).",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "get_settings",
            "Read all live application preferences (theme_preset, attention_color, icon_pack, show_inline_buddies, default_sidebar_mode, terminal_font_size_px, terminal, ambient_visible, ambient_preset, dangerously_skip_permissions, confirm_close_session, keep_alive_enabled, debug_mode, notifications, status_bar, session_override_count, speak_tab_mode, control_tile_hidden, active_local_pack_id, and installed_addons).",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "get_recent_logs",
            "Read recent structured log lines from the in-memory ring buffer alongside the active log file path and total runtime error count.",
            json_object_schema(
                &[
                    (
                        "limit",
                        SchemaType::Scalar("integer"),
                        "Maximum number of recent log lines to return (default 50, max 200)",
                    ),
                    (
                        "level",
                        SchemaType::Scalar("string"),
                        "Optional severity filter: error, warn, or info",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "update_settings",
            "Update and persist one or more OwO Mux preferences live across the main cockpit and the Settings Session.",
            json_object_schema(
                &[
                    (
                        "theme_preset",
                        SchemaType::Scalar("string"),
                        "Built-in theme preset (owo-brass, midnight, nord, gruvbox, catppuccin, tokyo_night, monochrome_dark, slate-light, monochrome_light) or saved custom palette id",
                    ),
                    (
                        "attention_color",
                        SchemaType::NullableString,
                        "Needs-Attention highlight color (#RRGGBB, named swatch amber/cyan/violet/emerald/coral/crisp-white/crisp-ink, or 'default'/null to clear)",
                    ),
                    (
                        "icon_pack",
                        SchemaType::Scalar("string"),
                        "Buddy Icon Pack: owo_standard (owo) or agent",
                    ),
                    (
                        "custom_buddy_id",
                        SchemaType::NullableString,
                        "Saved custom Buddy character id applied workspace-wide to Sessions, or null/'none' to clear",
                    ),
                    (
                        "apply_to_all",
                        SchemaType::Scalar("boolean"),
                        "When true, clears all per-Session Buddy sprite overrides immediately so every Session uses the active Icon Pack or custom Buddy",
                    ),
                    (
                        "show_inline_buddies",
                        SchemaType::Scalar("boolean"),
                        "Show or hide inline animated Buddy sprites in the Left Sessions Sidebar",
                    ),
                    (
                        "default_sidebar_mode",
                        SchemaType::Scalar("string"),
                        "Preferred Left Sessions Sidebar mode: expanded or condensed",
                    ),
                    (
                        "terminal_font_size_px",
                        SchemaType::Scalar("number"),
                        "Terminal monospace font size in logical pixels (9..=28)",
                    ),
                    (
                        "ambient_visible",
                        SchemaType::Scalar("boolean"),
                        "Show or hide the top-middle ambient visualization bar",
                    ),
                    (
                        "ambient_preset",
                        SchemaType::Scalar("string"),
                        "Built-in ambient preset (harmonic_ribbons, topographic_isolines, constellation_telemetry, precision_oscilloscope, architectural_horizon, watchmaker_orbital_arcs) or saved custom ambient id",
                    ),
                    (
                        "dangerously_skip_permissions",
                        SchemaType::Scalar("boolean"),
                        "Pass skip-permissions flags for configured [agents.*] profiles that define one; off by default (requires orchestrate tier in MCP)",
                    ),
                    (
                        "confirm_close_session",
                        SchemaType::Scalar("boolean"),
                        "Show a confirmation dialog before closing a Session from interactive UI triggers (on by default)",
                    ),
                    (
                        "keep_alive_enabled",
                        SchemaType::Scalar("boolean"),
                        "Keep macOS awake via an unprivileged Keep Alive idle-sleep assertion while OwO Mux runs (on by default)",
                    ),
                    (
                        "debug_mode",
                        SchemaType::Scalar("boolean"),
                        "Enable or disable developer Debug Mode to unlock the F3 performance HUD and in-app benchmarks (off by default, zero overhead when disabled)",
                    ),
                    (
                        "toast_enabled",
                        SchemaType::Scalar("boolean"),
                        "Enable or disable bottom-right toast notifications",
                    ),
                    (
                        "bell_enabled",
                        SchemaType::Scalar("boolean"),
                        "Enable or disable the non-blocking macOS Bell chime on NeedsAttention and Ticket completion",
                    ),
                    (
                        "auto_dismiss",
                        SchemaType::Scalar("boolean"),
                        "When true, toasts auto-dismiss after auto_dismiss_secs; when false, toasts remain until clicked or dismissed",
                    ),
                    (
                        "auto_dismiss_secs",
                        SchemaType::Scalar("number"),
                        "Auto-dismiss timeout in seconds (2..=60, default 6)",
                    ),
                    (
                        "notify_on_attention",
                        SchemaType::Scalar("boolean"),
                        "Notify when an unfocused Session enters NeedsAttention",
                    ),
                    (
                        "notify_on_error",
                        SchemaType::Scalar("boolean"),
                        "Notify when runtime or Host errors occur",
                    ),
                    (
                        "notify_on_info",
                        SchemaType::Scalar("boolean"),
                        "Notify on informational and Ticket-Done completion events",
                    ),
                    (
                        "toast_info_color",
                        SchemaType::NullableString,
                        "Custom accent color for Info toasts (#RRGGBB, named swatch, or 'default'/null to inherit theme)",
                    ),
                    (
                        "toast_attention_color",
                        SchemaType::NullableString,
                        "Custom accent color for NeedsAttention toasts (#RRGGBB, named swatch, or 'default'/null to inherit theme)",
                    ),
                    (
                        "toast_error_color",
                        SchemaType::NullableString,
                        "Custom accent color for Error toasts (#RRGGBB, named swatch, or 'default'/null to inherit theme)",
                    ),
                    (
                        "toast_success_color",
                        SchemaType::NullableString,
                        "Custom accent color for Success / Ticket-Done toasts (#RRGGBB, named swatch, or 'default'/null to inherit theme)",
                    ),
                    (
                        "status_bar",
                        SchemaType::Scalar("object"),
                        "Optional nested Bottom Status Bar patch object (keys: visible, show_context_window, show_5h_quota, show_7d_quota, show_pace, show_subagents, show_folder, show_audit_button, show_system_summary)",
                    ),
                    (
                        "status_bar_visible",
                        SchemaType::Scalar("boolean"),
                        "Show or hide the Bottom Status Bar along the window bottom",
                    ),
                    (
                        "status_bar_show_context_window",
                        SchemaType::Scalar("boolean"),
                        "Show or hide active Session context window % in the Bottom Status Bar",
                    ),
                    (
                        "status_bar_show_5h_quota",
                        SchemaType::Scalar("boolean"),
                        "Show or hide 5-hour rolling plan quota in the Bottom Status Bar",
                    ),
                    (
                        "status_bar_show_7d_quota",
                        SchemaType::Scalar("boolean"),
                        "Show or hide 7-day rolling plan quota in the Bottom Status Bar",
                    ),
                    (
                        "status_bar_show_pace",
                        SchemaType::Scalar("boolean"),
                        "Show or hide 7-day burn pace delta in the Bottom Status Bar",
                    ),
                    (
                        "status_bar_show_subagents",
                        SchemaType::Scalar("boolean"),
                        "Show or hide active subagent count in the Bottom Status Bar",
                    ),
                    (
                        "status_bar_show_folder",
                        SchemaType::Scalar("boolean"),
                        "Show or hide the active Session folder basename in the Bottom Status Bar",
                    ),
                    (
                        "status_bar_show_audit_button",
                        SchemaType::Scalar("boolean"),
                        "Show or hide the Daily Audit button in the Bottom Status Bar",
                    ),
                    (
                        "status_bar_show_system_summary",
                        SchemaType::Scalar("boolean"),
                        "Show or hide the clickable System Monitor / Keep Alive pill in the Bottom Status Bar",
                    ),
                    (
                        "terminal",
                        SchemaType::Scalar("object"),
                        "Optional nested Ghostty-compatible terminal settings patch (keys: font_family, font_size_px [9..=28], line_height_percent [100..=200], cell_height_adjust_px [-32..=32], font_ligatures, font_features, ansi_palette_preset, ansi_palette_overrides, background_color, foreground_color, selection_background, selection_foreground, bold_is_bright, minimum_contrast_tenths [10..=210], cursor_style, cursor_blink, cursor_opacity_percent [10..=100], cursor_color, cursor_text_color, padding_x_px [0..=48], padding_y_px [0..=48], scrollback_limit_bytes [0..=104857600], mouse_scroll_multiplier [1..=10], copy_on_select, macos_option_as_alt, mouse_hide_while_typing, clipboard_write_policy, clipboard_paste_protection, predictive_echo)",
                    ),
                    (
                        "reset_terminal_defaults",
                        SchemaType::Scalar("boolean"),
                        "When true, resets all terminal settings to defaults before applying any sibling terminal or terminal_font_size_px fields",
                    ),
                    (
                        "speak_tab_mode",
                        SchemaType::StringEnum(&["auto", "always", "hidden"]),
                        "OwO Speak Dictation Context Tile mode (hidden disables the tile, auto re-enables it)",
                    ),
                    (
                        "control_tile_hidden",
                        SchemaType::Scalar("boolean"),
                        "Hide (true) or show (false) the OwO Control Context Tile",
                    ),
                    (
                        "local_buddy_pack",
                        SchemaType::Scalar("string"),
                        "Unlocked local Buddy pack id applied workspace-wide",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "list_terminal_themes",
            "List the active terminal palette preset and all 11 built-in Ghostty-compatible 16-color terminal schemes (id, label, is_light, surface/cursor/selection hex colors, and palette_16).",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "import_ghostty_config",
            "Import or dry-run preview a Ghostty configuration from a local file path, inline config text, or standard macOS Ghostty config paths.",
            json_object_schema(
                &[
                    (
                        "path",
                        SchemaType::Scalar("string"),
                        "Optional path to a regular Ghostty config file (mutually exclusive with content; expands ~/; rejects symlinks; max 256 KiB; omitting both path and content probes standard macOS paths)",
                    ),
                    (
                        "content",
                        SchemaType::Scalar("string"),
                        "Optional raw Ghostty config text to parse inline (mutually exclusive with path; max 256 KiB)",
                    ),
                    (
                        "dry_run",
                        SchemaType::Scalar("boolean"),
                        "When true, parses and previews applied_keys, ignored_keys, warnings, and resulting settings without mutating live preferences",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "send_toast",
            "Enqueue a bottom-right toast notification (and optional Bell chime) honoring persisted NotificationSettings.",
            json_object_schema(
                &[
                    (
                        "kind",
                        SchemaType::Scalar("string"),
                        "Notification kind: info (default), attention (or needs_attention), error, or success",
                    ),
                    (
                        "title",
                        SchemaType::Scalar("string"),
                        "Required non-empty toast heading (max 120 chars)",
                    ),
                    (
                        "body",
                        SchemaType::Scalar("string"),
                        "Optional detail body line (max 400 chars)",
                    ),
                    (
                        "session_id",
                        SchemaType::Scalar("integer"),
                        "Optional Session ID focused immediately when clicking the toast body",
                    ),
                    (
                        "action",
                        SchemaType::Scalar("string"),
                        "Optional action button target: open_settings (or configure)",
                    ),
                    (
                        "action_label",
                        SchemaType::Scalar("string"),
                        "Optional custom label for the action button (requires action; defaults to 'Configure')",
                    ),
                ],
                &["title"],
            ),
        ),
        tool_descriptor(
            "dismiss_toasts",
            "Dismiss one active bottom-right toast by toast_id or clear all active toasts when omitted.",
            json_object_schema(
                &[(
                    "toast_id",
                    SchemaType::Scalar("integer"),
                    "Optional toast ID to dismiss; omit to dismiss all active toasts",
                )],
                &[],
            ),
        ),
        tool_descriptor(
            "navigate_ui",
            "Open, close, or switch OwO Mux UI surfaces (settings, kanban, ticket_detail, command_palette, icon_picker, ambient_picker, system_monitor, session_tracker, runbook_popover, debug_hud, sidebar_mode, right_tab) and return live UI + window_id metadata.",
            json_object_schema(
                &[
                    (
                        "target",
                        SchemaType::Scalar("string"),
                        "UI target: settings, kanban, ticket_detail, command_palette, icon_picker, ambient_picker, system_monitor, session_tracker, runbook_popover, debug_hud, sidebar_mode, or right_tab",
                    ),
                    (
                        "action",
                        SchemaType::Scalar("string"),
                        "Action: open/close for overlays & Settings, expanded/condensed for sidebar_mode, tickets/artifacts for right_tab",
                    ),
                    (
                        "ticket_id",
                        SchemaType::Scalar("string"),
                        "Required when opening ticket_detail or runbook_popover (canonical Ticket id, e.g. owner/repo#137)",
                    ),
                    (
                        "query",
                        SchemaType::Scalar("string"),
                        "Optional initial search query when opening command_palette",
                    ),
                    (
                        "session_id",
                        SchemaType::Scalar("integer"),
                        "Optional target Session numeric id when opening icon_picker (defaults to active Session)",
                    ),
                    (
                        "tab",
                        SchemaType::Scalar("string"),
                        "Optional Settings tab (route of the mux webview Session) when opening settings: appearance, terminal, workspace, alerts, or hosts",
                    ),
                ],
                &["target", "action"],
            ),
        ),
        tool_descriptor(
            "toggle_debug_hud",
            "Toggle or explicitly open/close the Minecraft F3-style live performance HUD overlay (requires Debug Mode enabled).",
            json_object_schema(
                &[(
                    "open",
                    SchemaType::Scalar("boolean"),
                    "Optional explicit visibility (true = open, false = close); omit to toggle",
                )],
                &[],
            ),
        ),
        tool_descriptor(
            "run_debug_benchmark",
            "Run the repeatable in-app core performance benchmark suite (VT parse, palette fuzzy rank, ambient render, status bar projection) and return structured JSON timings (requires Debug Mode enabled).",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "list_panels",
            "List OwO Mux Panels, their visibility, and any registered Rust -> WASM visualization Panels.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "toggle_panel",
            "Toggle visibility of a single built-in Panel slot (buddies, tickets, or artifact; sidebar and terminal cannot be hidden).",
            json_object_schema(
                &[(
                    "slot",
                    SchemaType::Scalar("string"),
                    "Panel slot to toggle: buddies, tickets, or artifact (sidebar and terminal stay visible)",
                )],
                &["slot"],
            ),
        ),
        tool_descriptor(
            "reset_layout",
            "Reset Panel visibility to the default layout preset (Cmd+Shift+0 equivalent) and close transient popovers.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "open_artifact",
            "Open a local HTML file, local HTML folder, or WASM directory in the docked Artifact Panel; an http(s) URL opens in the default browser, never inside the app.",
            json_object_schema(
                &[
                    (
                        "target",
                        SchemaType::Scalar("string"),
                        "http(s) URL or local HTML/WASM path",
                    ),
                    (
                        "title",
                        SchemaType::Scalar("string"),
                        "Optional Artifact display title",
                    ),
                ],
                &["target"],
            ),
        ),
        tool_descriptor(
            "close_artifact",
            "Tear down the active Artifact WKWebView and loopback asset server cleanly.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "open_ui_surface",
            "Focus the owo ui webview Session for <surface>[/<path>], creating a sidebar Session (served over the local 0600 Unix socket) when none is open.",
            json_object_schema(
                &[
                    (
                        "surface",
                        SchemaType::StringEnum(&[
                            "config", "mux", "speak", "hardware", "macros", "maker", "harness",
                            "install", "approve", "print",
                        ]),
                        "Allowlisted OwO UI surface slug (config|mux|speak|hardware|macros|maker|harness|install|approve|print)",
                    ),
                    (
                        "path",
                        SchemaType::Scalar("string"),
                        "Optional deep-link route: /-separated segments of [A-Za-z0-9_-], at most 128 bytes (for example jobs or setup/keys)",
                    ),
                ],
                &["surface"],
            ),
        ),
        tool_descriptor(
            "open_suite",
            "Open or focus a built-in (game, hardware, print) or owo.toml [suites.<slug>] multi-tool workspace folder with linked Terminal (Driver) and Unified Browser sessions.",
            json_object_schema(
                &[
                    (
                        "suite",
                        SchemaType::Scalar("string"),
                        "Canonical suite slug (game, hardware, print, or user-defined [suites.<slug>])",
                    ),
                    (
                        "workspace",
                        SchemaType::Scalar("string"),
                        "Optional working directory bound to the suite's Terminal (Driver) and Browser sessions",
                    ),
                    (
                        "folder_name",
                        SchemaType::Scalar("string"),
                        "Optional sidebar folder name override grouping the suite's sessions",
                    ),
                ],
                &["suite"],
            ),
        ),
        tool_descriptor(
            "close_ui_surface",
            "Close hosted owo-ui:// WebView surface(s), or close all UI surfaces/artifact tabs and hide GPUI windows without quitting.",
            json_object_schema(
                &[
                    (
                        "surface",
                        SchemaType::Scalar("string"),
                        "Optional UI surface slug (^[a-z0-9][a-z0-9_-]{0,31}$) to close; mutually exclusive with all=true",
                    ),
                    (
                        "all",
                        SchemaType::Scalar("boolean"),
                        "When true, closes all hosted owo-ui:// WebViews, artifact tabs, secondary GPUI windows, and hides the main window without quitting",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "close_center_view",
            "Close the active Center Stage artifact tab, or else the active owo ui webview Session (like Cmd+W).",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "register_wasm_panel",
            "Register a validated Rust -> WASM visualization directory (index.html + .wasm) as a reloadable Panel.",
            json_object_schema(
                &[
                    (
                        "id",
                        SchemaType::Scalar("string"),
                        "Unique ASCII slug for the WASM Panel",
                    ),
                    (
                        "path",
                        SchemaType::Scalar("string"),
                        "Local directory containing index.html and a .wasm module",
                    ),
                    (
                        "title",
                        SchemaType::Scalar("string"),
                        "Optional display title",
                    ),
                    (
                        "open",
                        SchemaType::Scalar("boolean"),
                        "Whether to open the Panel immediately (default true)",
                    ),
                ],
                &["id", "path"],
            ),
        ),
        tool_descriptor(
            "reload_panel",
            "Reload the docked Artifact Panel, a registered WASM Panel by id, or refresh the Tickets Panel.",
            json_object_schema(
                &[(
                    "panel_id",
                    SchemaType::Scalar("string"),
                    "Optional panel id ('artifact', 'tickets', or a registered WASM panel id)",
                )],
                &[],
            ),
        ),
        tool_descriptor(
            "set_layout",
            "Update Panel visibility using a named preset (default, focus, review) and/or explicit per-Panel booleans.",
            json_object_schema(
                &[
                    (
                        "preset",
                        SchemaType::Scalar("string"),
                        "Optional preset: default, focus, or review",
                    ),
                    (
                        "sidebar",
                        SchemaType::Scalar("boolean"),
                        "Keep the Left Sessions Sidebar visible (false is rejected because the Sidebar cannot be hidden)",
                    ),
                    (
                        "buddies_sliver",
                        SchemaType::Scalar("boolean"),
                        "Show/hide inline Buddy sprites on Sidebar Session rows",
                    ),
                    (
                        "tickets",
                        SchemaType::Scalar("boolean"),
                        "Show/hide the Tickets tab in the right drawer (mutually exclusive with artifact)",
                    ),
                    (
                        "artifact",
                        SchemaType::Scalar("boolean"),
                        "Show/hide the Artifacts tab in the right drawer (mutually exclusive with tickets; takes precedence if both true)",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "set_theme",
            "Switch the live OwO Mux theme preset (owo-brass, midnight, nord, gruvbox, catppuccin, tokyo_night, monochrome_dark, slate-light, monochrome_light) and/or #RRGGBB color overrides.",
            json_object_schema(
                &[
                    ("preset", SchemaType::Scalar("string"), "Theme preset name"),
                    (
                        "overrides",
                        SchemaType::Scalar("object"),
                        "Optional map of theme color token names to #RRGGBB hex values",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "get_keep_alive_status",
            "Inspect live Keep Alive status, AC/battery/display clamshell classification, lid-safe remote Sessions, popover state, and probe error.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "toggle_keep_alive",
            "Toggle the unprivileged macOS Keep Alive idle-sleep assertion on or off and refresh live power telemetry.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "request_lid_sleep_approval",
            "Stage a human-gated lid-sleep override approval request when the Keep Alive state is awaiting approval.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "create_folder",
            "Create a new collapsible Sidebar Session folder, optionally wrapping an existing Session.",
            json_object_schema(
                &[
                    (
                        "name",
                        SchemaType::Scalar("string"),
                        "Optional display name for the folder (defaults to New Folder)",
                    ),
                    (
                        "session_id",
                        SchemaType::Scalar("integer"),
                        "Optional existing Session id to move into the new folder",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "rename_folder",
            "Rename an existing collapsible Sidebar Session folder.",
            json_object_schema(
                &[
                    (
                        "folder_id",
                        SchemaType::Scalar("string"),
                        "Target folder id",
                    ),
                    (
                        "name",
                        SchemaType::Scalar("string"),
                        "New non-empty folder name",
                    ),
                ],
                &["folder_id", "name"],
            ),
        ),
        tool_descriptor(
            "set_folder_collapsed",
            "Collapse or expand an existing Sidebar Session folder.",
            json_object_schema(
                &[
                    (
                        "folder_id",
                        SchemaType::Scalar("string"),
                        "Target folder id",
                    ),
                    (
                        "collapsed",
                        SchemaType::Scalar("boolean"),
                        "True to collapse, false to expand",
                    ),
                ],
                &["folder_id", "collapsed"],
            ),
        ),
        tool_descriptor(
            "move_session_to_folder",
            "Move a Session into a Sidebar folder or pass null to ungroup it back to root.",
            json_object_schema(
                &[
                    (
                        "session_id",
                        SchemaType::Scalar("integer"),
                        "Target Session numeric id",
                    ),
                    (
                        "folder_id",
                        SchemaType::NullableString,
                        "Destination folder id, or null to ungroup to root",
                    ),
                ],
                &["session_id"],
            ),
        ),
        tool_descriptor(
            "ungroup_folder",
            "Delete a Sidebar folder while keeping all member Sessions open at root.",
            json_object_schema(
                &[(
                    "folder_id",
                    SchemaType::Scalar("string"),
                    "Target folder id to ungroup",
                )],
                &["folder_id"],
            ),
        ),
        tool_descriptor(
            "reorder_sidebar_items",
            "Reorder Sidebar Sessions and/or folders into an explicit sequence.",
            json_object_schema(
                &[
                    (
                        "session_ids",
                        SchemaType::Scalar("array"),
                        "Optional ordered array of Session numeric ids",
                    ),
                    (
                        "folder_ids",
                        SchemaType::StringArray,
                        "Optional ordered array of folder ids",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "list_agent_profiles",
            "List configured [agents.<id>] coding-agent profiles with command, prompt args, skip-permissions flag, and scrub_env.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "list_unattached_tmux_panes",
            "List live unattached tmux panes discovered across configured Hosts.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "list_session_history",
            "List closed Session history entries persisted in session-history.json.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "delete_session_history_entry",
            "Delete a single closed Session history entry by 0-based index, tmux_pane_id, or title.",
            json_object_schema(
                &[
                    (
                        "index",
                        SchemaType::Scalar("integer"),
                        "Optional 0-based index from list_session_history",
                    ),
                    (
                        "tmux_pane_id",
                        SchemaType::Scalar("string"),
                        "Optional tmux pane id to match",
                    ),
                    (
                        "title",
                        SchemaType::Scalar("string"),
                        "Optional closed Session title to match",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "clear_session_history",
            "Clear all closed Session history entries from session-history.json.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "delete_preset",
            "Delete a saved workspace preset file from ~/.config/owo/workspaces/<slug>.toml.",
            json_object_schema(
                &[(
                    "slug",
                    SchemaType::Scalar("string"),
                    "Validated workspace preset slug to delete",
                )],
                &["slug"],
            ),
        ),
        tool_descriptor(
            "refresh_all",
            "Trigger a full cockpit refresh (Cmd+R equivalent) and terminal redraw.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "refresh_tickets",
            "Trigger a Tickets panel refresh from configured GitHub/local sources.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "refresh_artifacts",
            "Trigger a discovered Artifacts panel refresh.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "refresh_system_monitor",
            "Trigger an immediate System Monitor telemetry refresh.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "open_artifact_in_browser",
            "Open the active center-stage artifact or a specified artifact path in the default external browser.",
            json_object_schema(
                &[(
                    "path",
                    SchemaType::Scalar("string"),
                    "Optional artifact path (defaults to active center-stage artifact)",
                )],
                &[],
            ),
        ),
        tool_descriptor(
            "show_terminal_keep_tabs",
            "Return center stage to the active terminal while keeping open artifact tabs.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "open_sample_artifact",
            "Materialize and open a bundled sample WASM or HTML artifact.",
            json_object_schema(
                &[(
                    "kind",
                    SchemaType::StringEnum(&["wasm", "html"]),
                    "Sample artifact kind: wasm (default) or html",
                )],
                &[],
            ),
        ),
        tool_descriptor(
            "launch_speak",
            "Launch OwO Speak and trigger a transcript repoll.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "refresh_speak_transcripts",
            "Refresh OwO Speak transcripts and snippets.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "select_speak_tab",
            "Select the active filter tab inside the OwO Speak transcripts drawer.",
            json_object_schema(
                &[(
                    "tab",
                    SchemaType::StringEnum(&["all", "dictations", "meetings", "snippets"]),
                    "Target OwO Speak filter tab",
                )],
                &["tab"],
            ),
        ),
        tool_descriptor(
            "open_speak_transcript",
            "Open an OwO Speak transcript detail view by id.",
            json_object_schema(
                &[("id", SchemaType::Scalar("string"), "Transcript id to open")],
                &["id"],
            ),
        ),
        tool_descriptor(
            "close_speak_transcript",
            "Close the currently open OwO Speak transcript detail view.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "select_system_monitor_host",
            "Select a registered Host to display in the built-in System Monitor WebView.",
            json_object_schema(
                &[(
                    "host_id",
                    SchemaType::Scalar("string"),
                    "Registered Host id",
                )],
                &["host_id"],
            ),
        ),
        tool_descriptor(
            "list_local_buddy_packs",
            "List unlocked local Buddy character packs discovered on disk.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "preview_ambient",
            "Preview a built-in ambient preset or saved custom ambient without persisting it.",
            json_object_schema(
                &[
                    (
                        "preset",
                        SchemaType::Scalar("string"),
                        "Built-in ambient preset id (mutually exclusive with custom_ambient_id)",
                    ),
                    (
                        "custom_ambient_id",
                        SchemaType::Scalar("string"),
                        "Saved custom ambient id (mutually exclusive with preset)",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "clear_ambient_preview",
            "Clear any active live ambient preview.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "next_ambient_preset",
            "Cycle to the next built-in ambient preset.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "cycle_panel_layout",
            "Cycle the cockpit panel layout state.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "toggle_drawer_section",
            "Toggle a per-Session collapsible section inside the Tickets or Artifacts drawer.",
            json_object_schema(
                &[
                    (
                        "drawer",
                        SchemaType::StringEnum(&["tickets", "artifacts"]),
                        "Target drawer: tickets or artifacts",
                    ),
                    (
                        "session_id",
                        SchemaType::Scalar("integer"),
                        "Target Session numeric id",
                    ),
                ],
                &["drawer", "session_id"],
            ),
        ),
        tool_descriptor(
            "dismiss_ticket_dispatch_notice",
            "Dismiss the active ticket dispatch notice banner in the Tickets drawer.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "set_buddy_species",
            "Switch a Session's Buddy to a built-in OwO Standard character, cross-pack icon (\"<pack>:<slug>\"), custom Buddy (\"custom:<slug>\"), or local pack character (\"pack:<pack-id>:<char-id>\").",
            json_object_schema(
                &[
                    (
                        "session_id",
                        SchemaType::Scalar("integer"),
                        "Target Session numeric id",
                    ),
                    (
                        "species",
                        SchemaType::Scalar("string"),
                        "Built-in OwO Standard species slug/alias, cross-pack icon (\"<pack>:<slug>\"), custom Buddy (\"custom:<slug>\"), or local pack character (\"pack:<pack-id>:<char-id>\")",
                    ),
                ],
                &["session_id", "species"],
            ),
        ),
        tool_descriptor(
            "set_buddy_sprite",
            "Customize a Session's Buddy with a built-in species, cross-pack icon (\"<pack>:<slug>\"), custom Buddy (\"<slug>\" or \"custom:<slug>\"), local pack character (\"pack:<pack-id>:<char-id>\"), custom RGBA base64 pixel grid, or clear: true.",
            json_object_schema(
                &[
                    (
                        "session_id",
                        SchemaType::Scalar("integer"),
                        "Target Session numeric id",
                    ),
                    (
                        "species",
                        SchemaType::Scalar("string"),
                        BUILTIN_SPECIES_SCHEMA_HELP,
                    ),
                    (
                        "icon",
                        SchemaType::Scalar("string"),
                        BUILTIN_ICON_SCHEMA_HELP,
                    ),
                    (
                        "custom_buddy_id",
                        SchemaType::Scalar("string"),
                        "Saved custom Buddy id (\"<slug>\") or local pack character id (\"pack:<pack-id>:<char-id>\")",
                    ),
                    (
                        "custom_rgba",
                        SchemaType::Scalar("object"),
                        "Custom RGBA sprite {width, height, rgba_base64}",
                    ),
                    (
                        "clear",
                        SchemaType::Scalar("boolean"),
                        "Clear sprite override back to active pack default",
                    ),
                ],
                &["session_id"],
            ),
        ),
        tool_descriptor(
            "create_palette",
            "Create or update a saved custom color palette persisted atomically in assets/palettes/<id>.json (customize tier).",
            json_object_schema(
                &[
                    (
                        "id",
                        SchemaType::Scalar("string"),
                        "Unique lowercase slug matching ^[a-z0-9][a-z0-9_-]{0,47}$ (cannot shadow built-in presets)",
                    ),
                    (
                        "label",
                        SchemaType::Scalar("string"),
                        "Optional display label shown in Settings (defaults to title-cased id)",
                    ),
                    (
                        "base_preset",
                        SchemaType::Scalar("string"),
                        "Optional built-in ThemePreset to inherit unspecified tokens from (default: midnight)",
                    ),
                    (
                        "colors",
                        SchemaType::Scalar("object"),
                        "Map of ThemeColors token names to #RRGGBB hex strings (at least one token required)",
                    ),
                    (
                        "activate",
                        SchemaType::Scalar("boolean"),
                        "Immediately activate this palette live across windows (default: false)",
                    ),
                ],
                &["id", "colors"],
            ),
        ),
        tool_descriptor(
            "list_palettes",
            "List all built-in and saved custom color palettes along with the active palette selection.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "delete_palette",
            "Delete a saved custom color palette from assets/palettes/<id>.json (falling back cleanly if active).",
            json_object_schema(
                &[(
                    "id",
                    SchemaType::Scalar("string"),
                    "Saved custom palette slug id to delete",
                )],
                &["id"],
            ),
        ),
        tool_descriptor(
            "create_ambient",
            "Create or update a declarative procedural custom ambient persisted in assets/ambients/<id>.json and rendered natively by the ambient engine (customize tier).",
            json_object_schema(
                &[
                    (
                        "id",
                        SchemaType::Scalar("string"),
                        "Unique lowercase slug matching ^[a-z0-9][a-z0-9_-]{0,47}$ (cannot shadow built-in ambients)",
                    ),
                    (
                        "label",
                        SchemaType::Scalar("string"),
                        "Optional display label shown in Ambient popover and Settings",
                    ),
                    (
                        "speed",
                        SchemaType::Scalar("number"),
                        "Optional global animation speed multiplier (0.1..=4.0, default 1.0)",
                    ),
                    (
                        "gradient",
                        SchemaType::Scalar("array"),
                        "Required array of 1..=8 vertical background gradient stops [{pos, color}]",
                    ),
                    (
                        "layers",
                        SchemaType::Scalar("array"),
                        "Optional array of 0..=8 procedural layers (wave, nebula, caustic)",
                    ),
                    (
                        "particles",
                        SchemaType::Scalar("array"),
                        "Optional array of 0..=8 particle/sprite groups (drift, swim, float)",
                    ),
                    (
                        "events",
                        SchemaType::Scalar("array"),
                        "Optional array of 0..=4 periodic highlight events (streak, burst)",
                    ),
                    (
                        "activate",
                        SchemaType::Scalar("boolean"),
                        "Immediately activate this custom ambient and show the ambient bar (default: false)",
                    ),
                ],
                &["id", "gradient"],
            ),
        ),
        tool_descriptor(
            "list_ambients",
            "List all built-in and saved custom procedural ambients along with the active ambient selection.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "delete_ambient",
            "Delete a saved custom procedural ambient from assets/ambients/<id>.json (falling back cleanly if active).",
            json_object_schema(
                &[(
                    "id",
                    SchemaType::Scalar("string"),
                    "Saved custom ambient slug id to delete",
                )],
                &["id"],
            ),
        ),
        tool_descriptor(
            "create_buddy_sprite",
            "Create or update a multi-state custom Buddy character (idle/working/attention/error frames in pixel_grid, rgba, or png format) persisted in assets/buddies/<id>/ (customize tier).",
            json_object_schema(
                &[
                    (
                        "id",
                        SchemaType::Scalar("string"),
                        "Unique lowercase slug matching ^[a-z0-9][a-z0-9_-]{0,47}$",
                    ),
                    (
                        "label",
                        SchemaType::Scalar("string"),
                        "Optional display label shown in the Choose Character picker",
                    ),
                    (
                        "description",
                        SchemaType::Scalar("string"),
                        "Optional short description stored in manifest.json",
                    ),
                    (
                        "frames",
                        SchemaType::Scalar("object"),
                        "Map of state names (idle, working, attention, error) to a frame object or array of 1..=8 frame objects (pixel_grid, rgba, or png)",
                    ),
                    (
                        "session_id",
                        SchemaType::Scalar("integer"),
                        "Optional Session id to immediately assign this custom Buddy to",
                    ),
                    (
                        "apply_to_all",
                        SchemaType::Scalar("boolean"),
                        "Immediately apply this custom Buddy workspace-wide across all Sessions (default: false)",
                    ),
                ],
                &["id", "frames"],
            ),
        ),
        tool_descriptor(
            "list_buddy_sprites",
            "List all saved custom Buddy characters stored in assets/buddies/ along with the active workspace custom Buddy.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "delete_buddy_sprite",
            "Delete a saved custom Buddy character from assets/buddies/<id>/ and clear any live references.",
            json_object_schema(
                &[(
                    "id",
                    SchemaType::Scalar("string"),
                    "Saved custom Buddy slug id to delete",
                )],
                &["id"],
            ),
        ),
        tool_descriptor(
            "set_buddy_note",
            "Set or clear (pass null) the compact inline note beside a Session's Buddy.",
            json_object_schema(
                &[
                    (
                        "session_id",
                        SchemaType::Scalar("integer"),
                        "Target Session numeric id",
                    ),
                    (
                        "note",
                        SchemaType::NullableString,
                        "Short note text (up to 32 chars) or null to clear",
                    ),
                ],
                &["session_id"],
            ),
        ),
        tool_descriptor(
            "rename_session",
            "Rename an existing Session to a custom user-visible title.",
            json_object_schema(
                &[
                    (
                        "session_id",
                        SchemaType::Scalar("integer"),
                        "Target Session numeric id",
                    ),
                    (
                        "title",
                        SchemaType::Scalar("string"),
                        "New non-empty Session display title",
                    ),
                ],
                &["session_id", "title"],
            ),
        ),
        tool_descriptor(
            "list_sessions",
            "List active Sessions with their Host, status, unread attention flag, linked Ticket, and Buddy.",
            json_object_schema(
                &[
                    (
                        "host_id",
                        SchemaType::Scalar("string"),
                        "Optional Host id filter (e.g. local, devbox)",
                    ),
                    (
                        "status",
                        SchemaType::Scalar("string"),
                        "Optional status filter: running, needs_attention, stopped, error",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "get_session_status",
            "Inspect live status, working directory, linked Ticket, and Buddy metadata for a single Session.",
            json_object_schema(
                &[(
                    "session_id",
                    SchemaType::Scalar("integer"),
                    "Target Session numeric id",
                )],
                &["session_id"],
            ),
        ),
        tool_descriptor(
            "register_external_app_session",
            "Register or idempotently update a generic external local desktop application Session in the Sidebar, or adopt an existing PTY Session in-place via adopt_session_id.",
            json_object_schema(
                &[
                    (
                        "title",
                        SchemaType::Scalar("string"),
                        "Display title rendered on the Sidebar Session card",
                    ),
                    (
                        "bundle_id",
                        SchemaType::Scalar("string"),
                        "Optional macOS bundle identifier (e.g. com.example.tool)",
                    ),
                    (
                        "app_name",
                        SchemaType::Scalar("string"),
                        "Optional desktop application display name",
                    ),
                    (
                        "pid",
                        SchemaType::Scalar("integer"),
                        "Optional positive OS process identifier",
                    ),
                    (
                        "surface",
                        SchemaType::Scalar("string"),
                        "Optional headless owo ui surface target (<surface>[/<path>], mutually exclusive with bundle_id/app_name/pid/window_key)",
                    ),
                    (
                        "window_key",
                        SchemaType::Scalar("string"),
                        "Optional per-window discriminator key for multi-window apps sharing the same PID/bundle_id/app_name",
                    ),
                    (
                        "folder",
                        SchemaType::Scalar("string"),
                        "Optional Sidebar folder name or ID (created if absent)",
                    ),
                    (
                        "adopt_session_id",
                        SchemaType::Scalar("integer"),
                        "Optional existing PTY Session numeric ID to adopt in-place",
                    ),
                ],
                &["title"],
            ),
        ),
        tool_descriptor(
            "release_external_app_session",
            "Detach an external desktop app from an adopted PTY Session (restoring its prior title and terminal view) or close a pure non-PTY external Session.",
            json_object_schema(
                &[(
                    "session_id",
                    SchemaType::Scalar("integer"),
                    "Target Session numeric id",
                )],
                &["session_id"],
            ),
        ),
        tool_descriptor(
            "set_session_status",
            "Update a Session's live status (running, needs_attention, error, stopped), optional custom Sidebar subtitle, and optional generic indicator (none, recording).",
            json_object_schema(
                &[
                    (
                        "session_id",
                        SchemaType::Scalar("integer"),
                        "Target Session numeric id",
                    ),
                    (
                        "status",
                        SchemaType::Scalar("string"),
                        "Target status: running, needs_attention, error, or stopped",
                    ),
                    (
                        "subtitle",
                        SchemaType::Scalar("string"),
                        "Optional custom subtitle shown under the Sidebar card (empty string clears)",
                    ),
                    (
                        "indicator",
                        SchemaType::Scalar("string"),
                        "Optional Sidebar corner indicator: none or recording (omitted leaves unchanged)",
                    ),
                ],
                &["session_id", "status"],
            ),
        ),
        tool_descriptor(
            "get_session_stage_rect",
            "Inspect global top-left logical macOS screen bounds and visibility state for a Session's center stage.",
            json_object_schema(
                &[(
                    "session_id",
                    SchemaType::Scalar("integer"),
                    "Target Session numeric id",
                )],
                &["session_id"],
            ),
        ),
        tool_descriptor(
            "list_configured_apps",
            "List declarative [mux.apps.<id>] external desktop app launchers configured in ~/.config/owo/mux.toml.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "list_presets",
            "List declarative workspace presets configured under ~/.config/owo/workspaces/<slug>.toml.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "save_preset",
            "Snapshot currently open non-helper/non-webview sessions and Sidebar folders to ~/.config/owo/workspaces/<slug>.toml.",
            json_object_schema(
                &[
                    (
                        "slug",
                        SchemaType::Scalar("string"),
                        "Validated workspace preset slug ([a-z0-9][a-z0-9_-]*)",
                    ),
                    (
                        "label",
                        SchemaType::Scalar("string"),
                        "Optional human-readable display label (defaults to slug)",
                    ),
                ],
                &["slug"],
            ),
        ),
        tool_descriptor(
            "focus_session",
            "Switch active cockpit focus to a Session by session_id or 1-based Sidebar index, clear its unread attention badge, and optionally bring the macOS window to the foreground (default true).",
            json_object_schema(
                &[
                    (
                        "session_id",
                        SchemaType::Scalar("integer"),
                        "Target Session numeric id (mutually exclusive with index)",
                    ),
                    (
                        "index",
                        SchemaType::Scalar("integer"),
                        "Target 1-based Sidebar Session index (mutually exclusive with session_id)",
                    ),
                    (
                        "activate",
                        SchemaType::Scalar("boolean"),
                        "Bring the OwO Mux window to the foreground and focus the terminal (default true)",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "cycle_session",
            "Cycle active cockpit focus to the next or previous Session in deterministic Sidebar order (wrapping cleanly) and optionally bring the macOS window to the foreground (default true).",
            json_object_schema(
                &[
                    (
                        "direction",
                        SchemaType::Scalar("string"),
                        "Traversal direction: next or prev",
                    ),
                    (
                        "activate",
                        SchemaType::Scalar("boolean"),
                        "Bring the OwO Mux window to the foreground and focus the terminal (default true)",
                    ),
                ],
                &["direction"],
            ),
        ),
        tool_descriptor(
            "focus_next_attention",
            "Jump to the next Session in NeedsAttention status (Cmd+Shift+U equivalent) and optionally bring the macOS window to the foreground (default true).",
            json_object_schema(
                &[(
                    "activate",
                    SchemaType::Scalar("boolean"),
                    "Bring the OwO Mux window to the foreground when a NeedsAttention Session is found (default true)",
                )],
                &[],
            ),
        ),
        tool_descriptor(
            "activate",
            "Bring the OwO Mux macOS window to the foreground and focus the active terminal pane.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "list_tickets",
            "List tracked open Tickets grouped by Frontier, Active, or Blocked state.",
            json_object_schema(
                &[
                    (
                        "state",
                        SchemaType::Scalar("string"),
                        "Optional state filter: frontier, active, blocked, closed",
                    ),
                    (
                        "repository",
                        SchemaType::Scalar("string"),
                        "Optional owner/repo filter",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "set_ticket_filter",
            "Switch the Tickets Panel filter (all, current-repo, frontier, active, or blocked).",
            json_object_schema(
                &[(
                    "filter",
                    SchemaType::Scalar("string"),
                    "Target filter: all, current-repo, frontier, active, or blocked",
                )],
                &["filter"],
            ),
        ),
        tool_descriptor(
            "focus_ticket",
            "Focus the live Session linked to a Ticket and optionally bring the OwO Mux window to the foreground (default true).",
            json_object_schema(
                &[
                    (
                        "ticket_id",
                        SchemaType::Scalar("string"),
                        "Canonical Ticket id (e.g. owner/repo#37)",
                    ),
                    (
                        "activate",
                        SchemaType::Scalar("boolean"),
                        "Bring the OwO Mux window to the foreground and focus the terminal (default true)",
                    ),
                ],
                &["ticket_id"],
            ),
        ),
        tool_descriptor(
            "browser.navigate",
            "Navigate the unified Browser (WKWebView) session to a validated URL, owo-ui:// surface, or local HTML/WASM path.",
            json_object_schema(
                &[
                    (
                        "url",
                        SchemaType::Scalar("string"),
                        "Target http(s)://, owo-ui://, owo-mux://, owo-artifact://, about:blank, or local HTML/WASM path",
                    ),
                    (
                        "title",
                        SchemaType::Scalar("string"),
                        "Optional display title shown in the Browser header",
                    ),
                ],
                &["url"],
            ),
        ),
        tool_descriptor(
            "browser.reload",
            "Reload the currently active Browser (WKWebView) session.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "browser.back",
            "Navigate backward in the active Browser (WKWebView) session history.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "browser.forward",
            "Navigate forward in the active Browser (WKWebView) session history.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "browser.dom_snapshot",
            "Return a structured DOM and visible text snapshot from the active Browser (WKWebView) document.",
            json_object_schema(
                &[(
                    "max_chars",
                    SchemaType::Scalar("integer"),
                    "Optional character budget capping returned snapshot text (1..=262144)",
                )],
                &[],
            ),
        ),
        tool_descriptor(
            "browser.console_logs",
            "Read buffered console.log/info/warn/error/debug entries captured from the active Browser (WKWebView).",
            json_object_schema(
                &[
                    (
                        "level",
                        SchemaType::StringEnum(&["log", "info", "warn", "error", "debug"]),
                        "Optional severity filter",
                    ),
                    (
                        "clear",
                        SchemaType::Scalar("boolean"),
                        "Clear buffered console logs after reading (default false)",
                    ),
                ],
                &[],
            ),
        ),
        tool_descriptor(
            "browser.network_log",
            "Read buffered fetch/XMLHttpRequest network entries captured from the active Browser (WKWebView).",
            json_object_schema(
                &[(
                    "clear",
                    SchemaType::Scalar("boolean"),
                    "Clear buffered network logs after reading (default false)",
                )],
                &[],
            ),
        ),
    ];

    if policy.prompt_user_staging {
        tools.push(tool_descriptor(
            "get_approval",
            "Read-only status check for a staged Pillar 5 Micro-Approval Card (`can_agent_self_approve: false`).",
            json_object_schema(
                &[(
                    "approval_id",
                    SchemaType::Scalar("string"),
                    "Approval card id (`apr_<hex>`)",
                )],
                &["approval_id"],
            ),
        ));
    }

    if policy.exposes_tier_in_tools_list(CapabilityTier::Orchestrate) {
        tools.push(tool_descriptor(
            "create_session",
            "[orchestrate] Spawn a new interactive terminal Session on a local or remote Host.",
            json_object_schema(
                &[
                    (
                        "host_id",
                        SchemaType::Scalar("string"),
                        "Target Host id (defaults to local Host)",
                    ),
                    (
                        "title",
                        SchemaType::Scalar("string"),
                        "Optional Session title",
                    ),
                    (
                        "working_directory",
                        SchemaType::Scalar("string"),
                        "Optional initial working directory",
                    ),
                    (
                        "program",
                        SchemaType::Scalar("string"),
                        "Optional executable to launch",
                    ),
                    (
                        "args",
                        SchemaType::StringArray,
                        "Optional argument list for program",
                    ),
                    (
                        "agent_profile",
                        SchemaType::Scalar("string"),
                        "Optional [agents.<id>] profile id to launch with profile command/args/scrub_env/skip-perms",
                    ),
                    (
                        "folder_id",
                        SchemaType::Scalar("string"),
                        "Optional Sidebar folder id to place the newly spawned Session into",
                    ),
                    (
                        "activate",
                        SchemaType::Scalar("boolean"),
                        "Bring the OwO Mux window to the foreground and focus the terminal (default true)",
                    ),
                ],
                &[],
            ),
        ));
        tools.push(tool_descriptor(
            "close_session",
            "[orchestrate] Close a target Session by id, or close the currently active Session when session_id is omitted.",
            json_object_schema(
                &[(
                    "session_id",
                    SchemaType::Scalar("integer"),
                    "Optional target Session numeric id (defaults to active Session)",
                )],
                &[],
            ),
        ));
        tools.push(tool_descriptor(
            "dispatch_ticket",
            "[orchestrate] Prepare a fresh git worktree and launch a linked agent Session for an open Ticket.",
            json_object_schema(
                &[
                    ("ticket_id", SchemaType::Scalar("string"), "Canonical Ticket id (e.g. owner/repo#18)"),
                    ("host_id", SchemaType::Scalar("string"), "Optional target Host id"),
                    ("agent", SchemaType::Scalar("string"), "Optional agent profile id from [agents.*] (built-in or custom) or executable command"),
                ],
                &["ticket_id"],
            ),
        ));
        tools.push(tool_descriptor(
            "open_ticket_launcher",
            "[orchestrate] Open the pre-filled worktree Dispatch launcher for an open Ticket.",
            json_object_schema(
                &[(
                    "ticket_id",
                    SchemaType::Scalar("string"),
                    "Canonical Ticket id (e.g. owner/repo#37)",
                )],
                &["ticket_id"],
            ),
        ));
        tools.push(tool_descriptor(
            "select_launcher_host",
            "[orchestrate] Select the target Host inside the currently open Ticket Dispatch launcher.",
            json_object_schema(
                &[(
                    "host_id",
                    SchemaType::Scalar("string"),
                    "Registered Host id (e.g. local, devbox)",
                )],
                &["host_id"],
            ),
        ));
        tools.push(tool_descriptor(
            "select_launcher_agent",
            "[orchestrate] Select the agent profile or CLI command inside the currently open Ticket Dispatch launcher.",
            json_object_schema(
                &[(
                    "agent",
                    SchemaType::Scalar("string"),
                    "Agent profile id from [agents.*] (built-in or custom) or executable command",
                )],
                &["agent"],
            ),
        ));
        tools.push(tool_descriptor(
            "confirm_ticket_launcher",
            "[orchestrate] Confirm and launch the currently open Ticket Dispatch launcher to prepare a worktree and spawn its linked Session.",
            json_object_schema(&[], &[]),
        ));
        tools.push(tool_descriptor(
            "cancel_ticket_launcher",
            "[orchestrate] Close the currently open Ticket Dispatch launcher and cancel any in-flight worktree launch.",
            json_object_schema(&[], &[]),
        ));
        tools.push(tool_descriptor(
            "send_keys",
            "[orchestrate] Send text, bracketed paste, Enter, and/or special/control keys to a Session's terminal PTY (defaults to active Session).",
            json_object_schema(
                &[
                    (
                        "session_id",
                        SchemaType::Scalar("integer"),
                        "Optional target Session numeric id (defaults to active Session)",
                    ),
                    (
                        "text",
                        SchemaType::Scalar("string"),
                        "Optional text payload to send before keys/enter",
                    ),
                    (
                        "key",
                        SchemaType::Scalar("string"),
                        "Optional single special/control key name (e.g. ctrl-c, escape, tab, up)",
                    ),
                    (
                        "keys",
                        SchemaType::StringArray,
                        "Optional ordered list of special/control key names (mutually exclusive with key)",
                    ),
                    (
                        "enter",
                        SchemaType::Scalar("boolean"),
                        "Append carriage return (Enter) after text and keys",
                    ),
                    (
                        "bracketed_paste",
                        SchemaType::Scalar("boolean"),
                        "Encode text using bracketed paste when supported",
                    ),
                ],
                &[],
            ),
        ));
        tools.push(tool_descriptor(
            "read_terminal",
            "[orchestrate] Capture visible viewport or scrollback terminal text (plain or markdown) and grid dimensions for a Session (defaults to active Session).",
            json_object_schema(
                &[
                    (
                        "session_id",
                        SchemaType::Scalar("integer"),
                        "Optional target Session numeric id (defaults to active Session)",
                    ),
                    (
                        "scrollback_lines",
                        SchemaType::Scalar("integer"),
                        "Optional number of recent scrollback + viewport lines to read (1..=5000)",
                    ),
                    (
                        "offset",
                        SchemaType::Scalar("integer"),
                        "Optional 0-based tail line offset back from the most recent line (0..=50000)",
                    ),
                    (
                        "format",
                        SchemaType::StringEnum(&["plain", "markdown"]),
                        "Optional output format: plain (default) or markdown",
                    ),
                    (
                        "copy_to_clipboard",
                        SchemaType::Scalar("boolean"),
                        "When true, also copy the formatted terminal text to the system clipboard (default false)",
                    ),
                ],
                &[],
            ),
        ));
        tools.push(tool_descriptor(
            "close_folder",
            "[orchestrate] Close every Session assigned to a Sidebar folder and remove the folder.",
            json_object_schema(
                &[(
                    "folder_id",
                    SchemaType::Scalar("string"),
                    "Target folder id to close",
                )],
                &["folder_id"],
            ),
        ));
        tools.push(tool_descriptor(
            "attach_tmux_pane",
            "[orchestrate] Attach a live unattached tmux pane into the Sidebar as a Session.",
            json_object_schema(
                &[
                    (
                        "host_id",
                        SchemaType::Scalar("string"),
                        "Host id owning the tmux pane",
                    ),
                    (
                        "tmux_pane_id",
                        SchemaType::Scalar("string"),
                        "Target tmux pane id (e.g. %3)",
                    ),
                ],
                &["host_id", "tmux_pane_id"],
            ),
        ));
        tools.push(tool_descriptor(
            "reopen_closed_session",
            "[orchestrate] Reopen a closed Session from session-history.json by 0-based index, tmux_pane_id, or title.",
            json_object_schema(
                &[
                    ("index", SchemaType::Scalar("integer"), "Optional 0-based index from list_session_history"),
                    ("tmux_pane_id", SchemaType::Scalar("string"), "Optional tmux pane id to match"),
                    ("title", SchemaType::Scalar("string"), "Optional closed Session title to match"),
                ],
                &[],
            ),
        ));
        tools.push(tool_descriptor(
            "clear_all_sessions",
            "[orchestrate] Close all clearable user Sessions (excluding docked Helper and Session Tracker).",
            json_object_schema(&[], &[]),
        ));
        tools.push(tool_descriptor(
            "clear_scrollback",
            "[orchestrate] Clear scrollback and redraw the prompt on the center or docked helper terminal (Cmd+K).",
            json_object_schema(
                &[("role", SchemaType::StringEnum(&["center", "helper"]), "Target terminal pane role: center (default) or helper")],
                &[],
            ),
        ));
        tools.push(tool_descriptor(
            "copy_terminal_screen",
            "[orchestrate] Capture visible terminal text in plain or markdown format and copy it to the system clipboard.",
            json_object_schema(
                &[
                    ("session_id", SchemaType::Scalar("integer"), "Optional target Session numeric id"),
                    ("role", SchemaType::StringEnum(&["center", "helper"]), "Target terminal pane role: center (default) or helper"),
                    ("format", SchemaType::StringEnum(&["plain", "markdown"]), "Output format: plain (default) or markdown"),
                ],
                &[],
            ),
        ));
        tools.push(tool_descriptor(
            "share_artifact_gist",
            "[orchestrate] Share the active center-stage or specified local HTML artifact as a GitHub Gist.",
            json_object_schema(
                &[
                    ("path", SchemaType::Scalar("string"), "Optional artifact path (defaults to active center-stage artifact)"),
                    ("title", SchemaType::Scalar("string"), "Optional gist share title override"),
                ],
                &[],
            ),
        ));
        tools.push(tool_descriptor(
            "ensure_helper_session",
            "[orchestrate] Ensure the docked OwO Helper terminal Session is running and return its session_id.",
            json_object_schema(&[], &[]),
        ));
        tools.push(tool_descriptor(
            "restart_helper_session",
            "[orchestrate] Restart the docked OwO Helper terminal Session cleanly and return its session_id.",
            json_object_schema(&[], &[]),
        ));
        tools.push(tool_descriptor(
            "insert_speak_transcript",
            "[orchestrate] Insert OwO Speak transcript text (explicit text, transcript id, or active detail) into the active terminal pane.",
            json_object_schema(
                &[
                    ("text", SchemaType::Scalar("string"), "Optional explicit text to insert"),
                    ("id", SchemaType::Scalar("string"), "Optional transcript id to resolve text from"),
                ],
                &[],
            ),
        ));
        tools.push(tool_descriptor(
            "nudge_daily_audit",
            "[orchestrate] Nudge the active Session's daily audit prompt when an audit pill is pending.",
            json_object_schema(&[], &[]),
        ));
        tools.push(tool_descriptor(
            "capture_screenshot",
            "[orchestrate] Capture a PNG screenshot of the main cockpit or Settings macOS window client-side via screencapture -l <window_id>.",
            json_object_schema(
                &[
                    (
                        "window",
                        SchemaType::Scalar("string"),
                        "Target macOS window: main (default) or settings",
                    ),
                    (
                        "open",
                        SchemaType::Scalar("boolean"),
                        "When true and window is settings while closed, open Settings before capturing (default false)",
                    ),
                    (
                        "output",
                        SchemaType::Scalar("string"),
                        "Optional explicit PNG output file path",
                    ),
                ],
                &[],
            ),
        ));
        tools.push(tool_descriptor(
            "launch_configured_app",
            "[orchestrate] Launch or focus a declarative [mux.apps.<id>] external desktop app via explicit argv (zero shell) and register/focus its External App Session.",
            json_object_schema(
                &[(
                    "app_id",
                    SchemaType::Scalar("string"),
                    "Validated [mux.apps.<id>] table slug",
                )],
                &["app_id"],
            ),
        ));
        tools.push(tool_descriptor(
            "launch_preset",
            "[orchestrate] Idempotently launch a workspace preset from ~/.config/owo/workspaces/<slug>.toml (expanding includes and creating only missing folders and sessions).",
            json_object_schema(
                &[(
                    "slug",
                    SchemaType::Scalar("string"),
                    "Validated workspace preset slug ([a-z0-9][a-z0-9_-]*)",
                )],
                &["slug"],
            ),
        ));
        tools.push(tool_descriptor(
            "add_remote_host",
            "[orchestrate] Persist a remote SSH Host into mux.toml and connect it live.",
            json_object_schema(
                &[
                    (
                        "host_id",
                        SchemaType::Scalar("string"),
                        "New Host id (letters, digits, '-', '_', '.')",
                    ),
                    (
                        "ssh_alias",
                        SchemaType::Scalar("string"),
                        "ssh config alias or [user@]host",
                    ),
                    (
                        "label",
                        SchemaType::Scalar("string"),
                        "Optional display label (defaults to host_id)",
                    ),
                    (
                        "tmux_session",
                        SchemaType::Scalar("string"),
                        "Optional remote tmux anchor session name",
                    ),
                    (
                        "default_working_directory",
                        SchemaType::Scalar("string"),
                        "Optional absolute or ~/ remote directory for new Sessions",
                    ),
                ],
                &["host_id", "ssh_alias"],
            ),
        ));
        tools.push(tool_descriptor(
            "remove_remote_host",
            "[orchestrate] Remove a remote SSH Host from mux.toml and detach its Sessions without killing remote panes. Requires confirm: true.",
            json_object_schema(
                &[
                    ("host_id", SchemaType::Scalar("string"), "Remote Host id to remove"),
                    ("confirm", SchemaType::Scalar("boolean"), "Must be true"),
                ],
                &["host_id", "confirm"],
            ),
        ));
        tools.push(tool_descriptor(
            "manage_addon",
            "[orchestrate] Install or uninstall a first-party OwO add-on in the background via owo/brew argv. Uninstall requires confirm: true.",
            json_object_schema(
                &[
                    (
                        "addon",
                        SchemaType::StringEnum(&["speak", "control", "hardware", "harness"]),
                        "Add-on id",
                    ),
                    (
                        "action",
                        SchemaType::StringEnum(&["install", "uninstall"]),
                        "Lifecycle action",
                    ),
                    ("confirm", SchemaType::Scalar("boolean"), "Required true for uninstall"),
                ],
                &["addon", "action"],
            ),
        ));
        if policy.prompt_user_staging {
            tools.push(tool_descriptor(
                "request_orchestrate",
                "[orchestrate] Stage a 1-click human Micro-Approval Card (`owo ui approve`) requesting to enable `allow_orchestrate`.",
                json_object_schema(
                    &[(
                        "reason",
                        SchemaType::Scalar("string"),
                        "Optional plain-English explanation shown on the Micro-Approval Card",
                    )],
                    &[],
                ),
            ));
        }
        tools.push(tool_descriptor(
            "browser.click",
            "[orchestrate] Click an element by CSS selector or viewport (x, y) coordinates in the active Browser (WKWebView).",
            json_object_schema(
                &[
                    (
                        "selector",
                        SchemaType::Scalar("string"),
                        "Optional CSS selector to click",
                    ),
                    (
                        "x",
                        SchemaType::Scalar("integer"),
                        "Optional viewport X coordinate in logical pixels (must be paired with y)",
                    ),
                    (
                        "y",
                        SchemaType::Scalar("integer"),
                        "Optional viewport Y coordinate in logical pixels (must be paired with x)",
                    ),
                ],
                &[],
            ),
        ));
        tools.push(tool_descriptor(
            "browser.type",
            "[orchestrate] Type text into the focused element or target CSS selector in the active Browser (WKWebView).",
            json_object_schema(
                &[
                    (
                        "text",
                        SchemaType::Scalar("string"),
                        "Text string to type",
                    ),
                    (
                        "selector",
                        SchemaType::Scalar("string"),
                        "Optional CSS selector to focus before typing",
                    ),
                ],
                &["text"],
            ),
        ));
        tools.push(tool_descriptor(
            "browser.key",
            "[orchestrate] Dispatch a keyboard key press (keydown + keyup) in the active Browser (WKWebView).",
            json_object_schema(
                &[
                    (
                        "code",
                        SchemaType::Scalar("string"),
                        "DOM KeyboardEvent.code or key name (e.g. Enter, Space, ArrowRight)",
                    ),
                    (
                        "duration_ms",
                        SchemaType::Scalar("integer"),
                        "Optional hold duration in milliseconds before keyup (0..=10000)",
                    ),
                ],
                &["code"],
            ),
        ));
        tools.push(tool_descriptor(
            "browser.scroll",
            "[orchestrate] Scroll the active Browser (WKWebView) viewport or a scrollable element.",
            json_object_schema(
                &[
                    (
                        "delta_x",
                        SchemaType::Scalar("integer"),
                        "Horizontal scroll delta in pixels (default 0)",
                    ),
                    (
                        "delta_y",
                        SchemaType::Scalar("integer"),
                        "Vertical scroll delta in pixels (default 0)",
                    ),
                    (
                        "selector",
                        SchemaType::Scalar("string"),
                        "Optional CSS selector for a scrollable container",
                    ),
                ],
                &[],
            ),
        ));
        tools.push(tool_descriptor(
            "browser.screenshot",
            "[orchestrate] Capture a live PNG screenshot of the active Browser (WKWebView) viewport.",
            json_object_schema(
                &[(
                    "output",
                    SchemaType::Scalar("string"),
                    "Optional explicit output PNG path",
                )],
                &[],
            ),
        ));
        tools.push(tool_descriptor(
            "browser.eval_js",
            "[orchestrate] Evaluate a controlled JavaScript expression in the active Browser (WKWebView) and return its JSON value.",
            json_object_schema(
                &[(
                    "expr",
                    SchemaType::Scalar("string"),
                    "JavaScript expression to evaluate",
                )],
                &["expr"],
            ),
        ));
        tools.push(tool_descriptor(
            "quit",
            "[orchestrate] Cleanly quit the running OwO Mux desktop application and unlink control.sock.",
            json_object_schema(&[], &[]),
        ));
    }

    tools.retain(|descriptor| {
        descriptor
            .get("name")
            .and_then(JsonValue::as_str)
            .and_then(tool_tier_by_name)
            .is_some_and(|tier| policy.exposes_tier_in_tools_list(tier))
    });

    let mut result = BTreeMap::new();
    result.insert("tools".into(), JsonValue::Array(tools));
    JsonValue::Object(result)
}

/// Builds the canonical `owo-ctl/v1` `AbilityManifest` JSON for OwO Mux covering every CLI and MCP
/// action (`mux.<action>`), `mux.health`, `mux.version`, `mux.session.attention`, and the `mux` UI surface.
pub fn build_ability_manifest_json() -> JsonValue {
    let full_policy = McpPolicy {
        tier: McpPolicyTier::Allow,
        allow_orchestrate: true,
        deny_pty_descendants: false,
        verify_peer_token: false,
        prompt_user_staging: true,
    };
    let tools_list = build_tools_list_result(full_policy);
    let mut commands = Vec::new();
    if let Some(tools) = tools_list.get("tools").and_then(JsonValue::as_array) {
        for tool in tools {
            let Some(raw_name) = tool.get("name").and_then(JsonValue::as_str) else {
                continue;
            };
            let action = strip_mcp_tool_prefix(raw_name);
            let Some(tier) = tool_tier_by_name(action) else {
                continue;
            };
            let description = tool
                .get("description")
                .and_then(JsonValue::as_str)
                .unwrap_or_default();
            let input_schema = tool
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json_object_schema(&[], &[]));
            let (risk_tier, requires_approval) = match tier {
                CapabilityTier::Read => ("read_only", false),
                CapabilityTier::Customize => ("write", false),
                CapabilityTier::Orchestrate => ("privileged", false),
            };
            let manifest_action = action.replace('.', "_");
            commands.push(ability_command_json(
                &format!("mux.{manifest_action}"),
                description,
                input_schema,
                risk_tier,
                requires_approval,
            ));
        }
    }

    commands.push(ability_command_json(
        "mux.health",
        "Return non-blocking OwO Mux health status, UI heartbeat age, and subsystem readiness.",
        json_object_schema(&[], &[]),
        "read_only",
        false,
    ));
    commands.push(ability_command_json(
        "mux.version",
        "Return OwO Mux binary version, control protocol version, and process id.",
        json_object_schema(&[], &[]),
        "read_only",
        false,
    ));

    let mut attention_event = BTreeMap::new();
    attention_event.insert(
        "topic".into(),
        JsonValue::String("mux.session.attention".into()),
    );
    attention_event.insert(
        "description".into(),
        JsonValue::String(
            "Metadata-only notification emitted when a Mux Session enters or clears needs_attention state (<= 4 KiB; zero PTY text)."
                .into(),
        ),
    );

    let mut mux_surface = BTreeMap::new();
    mux_surface.insert("surface".into(), JsonValue::String("mux".into()));
    mux_surface.insert("title".into(), JsonValue::String("OwO Mux".into()));
    mux_surface.insert(
        "description".into(),
        JsonValue::String(
            "OwO Mux native terminal cockpit and parallel coding-agent session manager.".into(),
        ),
    );

    let mut manifest = BTreeMap::new();
    manifest.insert(
        "ctl_protocol_version".into(),
        JsonValue::String(OWO_CTL_PROTOCOL_SEMVER.into()),
    );
    manifest.insert("commands".into(), JsonValue::Array(commands));
    manifest.insert(
        "events".into(),
        JsonValue::Array(vec![JsonValue::Object(attention_event)]),
    );
    manifest.insert(
        "surfaces".into(),
        JsonValue::Array(vec![JsonValue::Object(mux_surface)]),
    );
    JsonValue::Object(manifest)
}

/// Canonical display path of OwO Mux's direct standalone `control.sock` advertised in `service/describe` and `register`.
pub const CANONICAL_DIRECT_SOCKET_DISPLAY: &str =
    "~/Library/Application Support/owo/mux/control.sock";

/// Canonical `owo-ctl/v1` capability list advertised by OwO Mux in `service/describe`, `hello`, and `register`.
pub const MUX_ABILITY_CAPABILITIES: &[&str] = &[
    "abilities",
    "commands",
    "health",
    "theme",
    "config",
    "updates",
    "events",
    "lifecycle",
];

/// Validates an open-world UI surface identifier (`^[a-z0-9][a-z0-9_-]{0,31}$`) per `[LIFE-01]`.
pub fn is_valid_ui_surface_id(surface: &str) -> bool {
    let bytes = surface.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Builds the canonical `service/describe` response payload matching `owo-ctl/v1` `RegisterParams`
/// so standalone `owo/mux/control.sock` fallback exposes the exact same `AbilityManifest`.
pub fn build_service_describe_result(
    version: &str,
    pid: u32,
    direct_socket_path: &str,
) -> JsonValue {
    let mut result = BTreeMap::new();
    result.insert("service_id".into(), JsonValue::String("mux".into()));
    result.insert("version".into(), JsonValue::String(version.into()));
    result.insert(
        "ctl_protocol_version".into(),
        JsonValue::String(OWO_CTL_PROTOCOL_SEMVER.into()),
    );
    result.insert("pid".into(), JsonValue::Integer(i64::from(pid)));
    result.insert(
        "direct_socket_path".into(),
        JsonValue::String(direct_socket_path.into()),
    );
    result.insert(
        "capabilities".into(),
        JsonValue::Array(
            MUX_ABILITY_CAPABILITIES
                .iter()
                .map(|cap| JsonValue::String((*cap).into()))
                .collect(),
        ),
    );
    result.insert("abilities".into(), build_ability_manifest_json());
    JsonValue::Object(result)
}

/// Constructs a single `AbilityManifest` `CommandSpec` JSON object with Draft 2020-12 schemas.
fn ability_command_json(
    name: &str,
    description: &str,
    input_schema: JsonValue,
    risk_tier: &str,
    requires_approval: bool,
) -> JsonValue {
    let mut output_schema = BTreeMap::new();
    output_schema.insert("type".into(), JsonValue::String("object".into()));

    let mut spec = BTreeMap::new();
    spec.insert("name".into(), JsonValue::String(name.into()));
    spec.insert("description".into(), JsonValue::String(description.into()));
    spec.insert("input_schema".into(), input_schema);
    spec.insert("output_schema".into(), JsonValue::Object(output_schema));
    spec.insert("risk_tier".into(), JsonValue::String(risk_tier.into()));
    spec.insert(
        "requires_approval".into(),
        JsonValue::Bool(requires_approval),
    );
    JsonValue::Object(spec)
}

/// JSON Schema property type emitted by `json_object_schema` for MCP `tools/list` descriptors.
#[derive(Clone, Copy)]
enum SchemaType {
    /// Single primitive JSON Schema type name (such as `"string"`, `"boolean"`, or `"integer"`).
    Scalar(&'static str),
    /// Nullable string schema `["string", "null"]` used for optional clearable fields.
    NullableString,
    /// Array-of-strings schema `{ "type": "array", "items": { "type": "string" } }`.
    StringArray,
    /// Restricted string enum schema `{ "type": "string", "enum": [...] }`.
    StringEnum(&'static [&'static str]),
}

/// Shared MCP schema description listing all built-in OwO Standard Buddy character slugs.
const BUILTIN_SPECIES_SCHEMA_HELP: &str = "Built-in OwO Standard species: pincer, owo_bot, neko, clack, pip, hex, spark, wisp, hoot, squid, sprout, byte, moth, bolt, shell, cloud";
/// Shared MCP schema description for cross-pack `"<pack>:<slug>"` Buddy icon identifiers.
const BUILTIN_ICON_SCHEMA_HELP: &str = "Cross-pack icon id \"<pack>:<slug>\" (packs: owo_standard, agent; owo_standard slugs: pincer, owo_bot, neko, clack, pip, hex, spark, wisp, hoot, squid, sprout, byte, moth, bolt, shell, cloud; agent slugs: claude_code, gemini_antigravity, codex, open_cli, shell)";

/// Extracts and validates the required `species` field against built-in OwO Standard character slugs and aliases.
fn require_buddy_species(
    tool: &str,
    args: &BTreeMap<String, JsonValue>,
) -> Result<crate::domain::BuddySpecies, ControlError> {
    let raw_species = require_non_empty_string(tool, args, "species")?;
    parse_species_name(&raw_species).map_err(|err| ControlError::InvalidParams {
        tool: tool.into(),
        message: err.to_string(),
    })
}

/// Builds a single MCP `tools/list` tool descriptor object with canonical `owo_mux_<action>` `name`, `description`, and `inputSchema`.
fn tool_descriptor(name: &str, description: &str, input_schema: JsonValue) -> JsonValue {
    let mut tool = BTreeMap::new();
    tool.insert(
        "name".into(),
        JsonValue::String(canonical_mcp_tool_name(name)),
    );
    tool.insert("description".into(), JsonValue::String(description.into()));
    tool.insert("inputSchema".into(), input_schema);
    JsonValue::Object(tool)
}

/// Builds the shared `open_artifact` result for a web URL handed to the default browser instead of the app (`#388`).
pub fn open_artifact_in_browser_response(
    target: String,
    title: Option<String>,
    url: String,
) -> JsonValue {
    let title = title.unwrap_or_else(|| url.clone());
    let mut out = BTreeMap::new();
    out.insert("opened".into(), JsonValue::Bool(true));
    out.insert(
        "opened_in".into(),
        JsonValue::String("default_browser".into()),
    );
    out.insert(
        "kind".into(),
        JsonValue::String(artifact_kind_wire_name(ArtifactKind::LiveUrl).into()),
    );
    out.insert("target".into(), JsonValue::String(target));
    out.insert("title".into(), JsonValue::String(title));
    out.insert("url".into(), JsonValue::String(url));
    JsonValue::Object(out)
}

/// Builds the shared `open_suite` result payload matching `owo-spec/products/owo-mux.md`.
pub fn open_suite_response(outcome: &crate::suites::OpenSuiteOutcome) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("opened".into(), JsonValue::Bool(true));
    out.insert("suite".into(), JsonValue::String(outcome.suite.clone()));
    out.insert(
        "folder_id".into(),
        JsonValue::String(outcome.folder_id.clone()),
    );
    out.insert(
        "folder".into(),
        JsonValue::String(outcome.folder_name.clone()),
    );
    out.insert(
        "workspace".into(),
        match &outcome.workspace {
            Some(ws) => JsonValue::String(ws.clone()),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "driver_session_id".into(),
        match outcome.driver_session_id {
            Some(id) => session_id_to_json(id),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "focused_session_id".into(),
        match outcome.focused_session_id {
            Some(id) => session_id_to_json(id),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "session_ids".into(),
        JsonValue::Array(
            outcome
                .session_ids
                .iter()
                .copied()
                .map(session_id_to_json)
                .collect(),
        ),
    );
    out.insert(
        "created_session_ids".into(),
        JsonValue::Array(
            outcome
                .created_session_ids
                .iter()
                .copied()
                .map(session_id_to_json)
                .collect(),
        ),
    );
    JsonValue::Object(out)
}

/// Builds the shared `open_ui_surface` result: the webview Session, whether it was created, and the Center Stage view.
pub fn open_ui_surface_response(
    session_id: SessionId,
    created: bool,
    target: &OwOUiWebViewTarget,
    center_view: &CenterStageView,
) -> JsonValue {
    let mut out = match target.to_json() {
        JsonValue::Object(map) => map,
        _ => BTreeMap::new(),
    };
    out.insert("opened".into(), JsonValue::Bool(true));
    out.insert("created".into(), JsonValue::Bool(created));
    out.insert("session_id".into(), session_id_to_json(session_id));
    out.insert("uri".into(), JsonValue::String(target.uri()));
    out.insert("center_view".into(), center_view.to_json());
    JsonValue::Object(out)
}

/// Builds a strict (`additionalProperties: false`) JSON Schema `object` definition from property tuples and required keys.
fn json_object_schema(properties: &[(&str, SchemaType, &str)], required: &[&str]) -> JsonValue {
    let mut props_map = BTreeMap::new();
    for (prop_name, prop_type, description) in properties {
        let mut prop = BTreeMap::new();
        match prop_type {
            SchemaType::Scalar(scalar_type) => {
                prop.insert("type".into(), JsonValue::String((*scalar_type).into()));
            }
            SchemaType::NullableString => {
                prop.insert(
                    "type".into(),
                    JsonValue::Array(vec![
                        JsonValue::String("string".into()),
                        JsonValue::String("null".into()),
                    ]),
                );
            }
            SchemaType::StringArray => {
                prop.insert("type".into(), JsonValue::String("array".into()));
                let mut item_schema = BTreeMap::new();
                item_schema.insert("type".into(), JsonValue::String("string".into()));
                prop.insert("items".into(), JsonValue::Object(item_schema));
            }
            SchemaType::StringEnum(variants) => {
                prop.insert("type".into(), JsonValue::String("string".into()));
                prop.insert(
                    "enum".into(),
                    JsonValue::Array(
                        variants
                            .iter()
                            .map(|variant| JsonValue::String((*variant).into()))
                            .collect(),
                    ),
                );
            }
        }
        prop.insert(
            "description".into(),
            JsonValue::String((*description).into()),
        );
        props_map.insert((*prop_name).to_string(), JsonValue::Object(prop));
    }
    let mut schema = BTreeMap::new();
    schema.insert("type".into(), JsonValue::String("object".into()));
    schema.insert("properties".into(), JsonValue::Object(props_map));
    if !required.is_empty() {
        schema.insert(
            "required".into(),
            JsonValue::Array(
                required
                    .iter()
                    .map(|name| JsonValue::String((*name).into()))
                    .collect(),
            ),
        );
    }
    schema.insert("additionalProperties".into(), JsonValue::Bool(false));
    JsonValue::Object(schema)
}

/// Simulated open Dispatch launcher state stored inside `SimControlServer`.
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Clone)]
struct SimDispatchLauncher {
    /// Target Ticket loaded into the simulated launcher.
    ticket: TicketRecord,
    /// Selected Host ID for the simulated dispatch.
    selected_host_id: HostId,
    /// Selected coding-agent CLI command.
    selected_agent: String,
    /// Synthetic checkout root path for the simulated repository.
    repo_root: String,
    /// Precomputed simulated `DispatchPlan` preview, or error string.
    cached_preview: Result<DispatchPlan, String>,
}

#[cfg(any(test, feature = "sim"))]
impl SimDispatchLauncher {
    /// Builds a simulated launcher state with a precomputed `DispatchPlan` preview resolved via `registry`.
    fn new(
        ticket: TicketRecord,
        selected_host_id: HostId,
        selected_agent: String,
        registry: &AgentRegistry,
    ) -> Self {
        let repo_root = format!("/tmp/{}", ticket.id.as_str().replace(['/', '#'], "-"));
        let cached_preview = plan_worktree_dispatch_with_registry(
            &DispatchRequest {
                ticket: ticket.clone(),
                host_id: selected_host_id.clone(),
                repo_root: repo_root.clone(),
                agent_command: selected_agent.clone(),
            },
            registry,
            false,
        )
        .map_err(|err| err.to_string());
        Self {
            ticket,
            selected_host_id,
            selected_agent,
            repo_root,
            cached_preview,
        }
    }

    /// Recomputes `cached_preview` after Host or Agent selection changes using `registry`.
    fn recompute_preview(&mut self, registry: &AgentRegistry) {
        self.cached_preview = plan_worktree_dispatch_with_registry(
            &DispatchRequest {
                ticket: self.ticket.clone(),
                host_id: self.selected_host_id.clone(),
                repo_root: self.repo_root.clone(),
                agent_command: self.selected_agent.clone(),
            },
            registry,
            false,
        )
        .map_err(|err| err.to_string());
    }

    /// Projects this simulated launcher into a `DispatchLauncherSnapshot`.
    fn snapshot(&self) -> DispatchLauncherSnapshot {
        let (branch, worktree_path, preview_error) = match &self.cached_preview {
            Ok(plan) => (
                Some(plan.branch_name.clone()),
                Some(plan.worktree_path.clone()),
                None,
            ),
            Err(err) => (None, None, Some(err.clone())),
        };
        DispatchLauncherSnapshot {
            open: true,
            ticket_id: Some(self.ticket.id.clone()),
            ticket_title: Some(self.ticket.title.clone()),
            host_id: Some(self.selected_host_id.clone()),
            agent: Some(self.selected_agent.clone()),
            repo_root: Some(self.repo_root.clone()),
            branch,
            worktree_path,
            preview_error,
            launching: false,
            error: None,
        }
    }
}

/// Metadata for the currently loaded Artifact inside `SimControlServer`, grouped so no fields can drift (`RULE-027`).
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct SimActiveArtifact {
    /// Classification of the active Artifact (`LiveUrl`, local HTML, or WASM).
    kind: ArtifactKind,
    /// Display title (custom override or derived label).
    title: String,
    /// Active URL served in the simulated Artifact host.
    url: String,
    /// Canonical root directory for local/WASM Artifacts, if any.
    root_dir: Option<String>,
    /// Relative entry filename (such as `index.html`) for local/WASM Artifacts, if any.
    entry_relative_path: Option<String>,
    /// Monotonic hot-reload revision for local/WASM Artifacts (`None` for live URLs, matching `CockpitShell`).
    revision: Option<u64>,
}

/// Compile-time gated in-memory `ControlServer` simulator (`PROG-039`, `PROG-045`).
#[cfg(any(test, feature = "sim"))]
pub struct SimControlServer {
    /// In-memory cockpit runtime driving simulated local/remote Sessions and terminals.
    runtime: CockpitRuntime<SimSessionBackend, SimTerminalBackend>,
    /// Simulated Buddy sprite/note state controller mirroring `CockpitShell`.
    buddies: BuddyStateController,
    /// Simulated Keep Alive controller backed by `SimPowerAssertion`.
    keep_alive: KeepAliveController<SimPowerAssertion>,
    /// Handle to the simulated power provider for test environment injection.
    power_sim: SimPowerAssertion,
    /// Latest simulated Keep Alive probe error, if any.
    keep_alive_error: Option<String>,
    /// Simulated per-Host connection status overrides keyed by `HostId`.
    host_connection_statuses: BTreeMap<HostId, HostConnectionStatus>,
    /// Simulated readiness flag indicating all configured persistent `tmux` Hosts finished initial sync.
    tmux_hosts_synced: bool,
    /// Currently active simulated color theme preset.
    theme_preset: ThemePreset,
    /// Currently active simulated custom palette slug, or `None` when a built-in preset is active.
    custom_palette_id: Option<String>,
    /// Resolved theme color tokens after applying any `set_theme` overrides.
    theme_colors: ThemeColors,
    /// Simulated in-memory modular local asset registry backing palette/ambient/buddy CRUD.
    assets: AssetRegistry,
    /// Persisted application preferences mirrored by `get_settings` and `update_settings`.
    app_settings: AppSettings,
    /// Simulated ambient bar visibility and preset state.
    ambient: AmbientSliverState,
    /// Live 2-state Left Sessions Sidebar mode.
    sidebar_mode: SidebarMode,
    /// Canonical Ticket ID selected inside the built-in Kanban WebView Session, if any.
    ticket_detail_id: Option<TicketId>,
    /// Whether the simulated Command Palette modal is currently open.
    command_palette_open: bool,
    /// Last simulated Command Palette query text, if open.
    command_palette_query: Option<String>,
    /// Whether the simulated Buddy Character Picker popover is currently open.
    icon_picker_open: bool,
    /// Canonical Ticket ID open inside the simulated runbook step-progress popover, if any.
    runbook_popover_ticket_id: Option<TicketId>,
    /// Whether the simulated Minecraft F3-style Debug HUD overlay is currently open.
    debug_hud_open: bool,
    /// Simulated macOS `CGWindowID` for the main cockpit window.
    main_window_id: Option<u32>,
    /// Map of registered WASM Panels keyed by Panel ID.
    wasm_panels: BTreeMap<String, RegisteredWasmPanel>,
    /// Currently loaded registered WASM Panel ID, preserved while the Artifacts tab is hidden.
    active_wasm_id: Option<String>,
    /// Currently loaded simulated Artifact metadata, or `None` when closed.
    active_artifact: Option<SimActiveArtifact>,
    /// Active simulated Center Stage view (`Terminal`, `WebViewSession`, or `Artifact`).
    center_view: CenterStageView,
    /// Latest simulated Artifact error banner message, if any.
    artifact_error: Option<String>,
    /// Monotonic counter incremented on each local/WASM Artifact open or reload for test assertions.
    artifact_revision: u64,
    /// Cached simulated Ticket records returned by `list_tickets` and targeted by `dispatch_ticket`.
    ticket_records: Vec<TicketRecord>,
    /// Active simulated Tickets Panel filter mode.
    ticket_filter: TicketFilter,
    /// Active simulated repository used when `ticket_filter` is `CurrentRepo`.
    current_repo: Option<RepoSlug>,
    /// Simulated Tickets Panel sync error, if any.
    tickets_status_error: Option<String>,
    /// Simulated Tickets Panel sync lifecycle phase.
    tickets_sync_phase: TicketSyncPhase,
    /// Simulated monotonic millisecond timestamp of the most recent completed Ticket sync.
    tickets_last_synced_at_ms: Option<u64>,
    /// Currently open simulated Dispatch launcher, if any.
    dispatch_launcher: Option<SimDispatchLauncher>,
    /// Declarative built-in and custom `[agents.*]` profiles backing simulated dispatch.
    agent_registry: AgentRegistry,
    /// Declarative `[mux.apps.<id>]` launchers exposed to `list_configured_apps` and `launch_configured_app`.
    configured_apps: Vec<ConfiguredMuxApp>,
    /// Simulated `~/.config/owo/workspaces/<slug>.toml` presets exposed to `list_presets`, `launch_preset`, and `save_preset`.
    workspace_presets: BTreeMap<String, WorkspacePreset>,
    /// Built-in and user-configured `[suites.<slug>]` definitions backing `open_suite`.
    suites_config: crate::suites::OwoSuitesConfig,
    /// Latest simulated top-level cockpit error banner, if any.
    last_error: Option<String>,
    /// Simulated bottom-right toast queue backing `send_toast` and `dismiss_toasts`.
    toasts: ToastCenter,
    /// In-memory Bell player double so simulated tests never emit audio (`PROG-039`).
    bell: SimBellPlayer,
    /// Monotonic simulated clock used when enqueuing toasts in `SimControlServer`.
    sim_toast_clock_ms: u64,
    /// Counter recording how many commands requested foreground macOS window activation.
    window_activations: u64,
    /// Flag set to `true` when `ControlCommand::Quit` is executed in tests.
    quit_requested: bool,
    /// Simulated installed first-party add-ons driven by `manage_addon`.
    installed_addons: Vec<OwOAddonId>,
    /// Simulated Browser (`WKWebView`) navigation history stack for `browser.*` unit/sim tests.
    sim_browser_history: Vec<String>,
    /// Current index within `sim_browser_history`, or `None` before the first `browser.navigate`.
    sim_browser_index: Option<usize>,
    /// Simulated buffered `console.*` entries returned by `browser.console_logs`.
    sim_browser_console_logs: Vec<JsonValue>,
    /// Simulated buffered `fetch`/`XHR` network entries returned by `browser.network_log`.
    sim_browser_network_logs: Vec<JsonValue>,
}

#[cfg(any(test, feature = "sim"))]
impl SimControlServer {
    /// Center Stage as `get_state` reports it: an open artifact tab, else the active Session's webview, else Terminal.
    fn effective_center_view(&self) -> CenterStageView {
        if self.center_view.is_terminal() {
            let controller = self.runtime.controller();
            center_view_for_session(
                controller
                    .active_session_id()
                    .and_then(|id| controller.session(id)),
            )
        } else {
            self.center_view.clone()
        }
    }

    /// Creates a `SimControlServer` initialized with local Host `local` and one active shell Session.
    pub fn new_with_local_session() -> Result<Self, CoreError> {
        let size = TerminalSize::new(
            SIM_TERMINAL_COLS,
            SIM_TERMINAL_ROWS,
            SIM_CELL_WIDTH_PX,
            SIM_CELL_HEIGHT_PX,
        )?;
        let local_host = Host::local(
            HostId::new(crate::host_config::DEFAULT_LOCAL_HOST_ID),
            crate::host_config::DEFAULT_LOCAL_HOST_LABEL,
        );
        let mut runtime = CockpitRuntime::new(
            local_host,
            SimSessionBackend::new(),
            size,
            |terminal_size| Ok(SimTerminalBackend::new(terminal_size)),
        );
        runtime.spawn_local_session("zsh".into(), Some("/tmp".into()))?;
        let power_sim = SimPowerAssertion::new(PowerEnvironment::default());
        let mut keep_alive = KeepAliveController::new(power_sim.clone());
        keep_alive.enable()?;
        Ok(Self {
            runtime,
            buddies: BuddyStateController::new(),
            keep_alive,
            power_sim,
            keep_alive_error: None,
            host_connection_statuses: BTreeMap::new(),
            tmux_hosts_synced: true,
            theme_preset: ThemePreset::Midnight,
            custom_palette_id: None,
            theme_colors: ThemeColors::default(),
            assets: AssetRegistry::in_memory(),
            app_settings: AppSettings::default(),
            ambient: AmbientSliverState::default(),
            sidebar_mode: SidebarMode::Expanded,
            ticket_detail_id: None,
            command_palette_open: false,
            command_palette_query: None,
            icon_picker_open: false,
            runbook_popover_ticket_id: None,
            debug_hud_open: false,
            main_window_id: Some(1001),
            wasm_panels: BTreeMap::new(),
            active_wasm_id: None,
            active_artifact: None,
            center_view: CenterStageView::Terminal,
            artifact_error: None,
            artifact_revision: 0,
            ticket_records: Vec::new(),
            ticket_filter: TicketFilter::AllWatchedRepos,
            current_repo: None,
            tickets_status_error: None,
            tickets_sync_phase: TicketSyncPhase::Idle,
            tickets_last_synced_at_ms: None,
            dispatch_launcher: None,
            agent_registry: AgentRegistry::builtin(),
            configured_apps: Vec::new(),
            workspace_presets: BTreeMap::new(),
            suites_config: crate::suites::OwoSuitesConfig::default(),
            last_error: None,
            toasts: ToastCenter::new(),
            bell: SimBellPlayer::new(),
            sim_toast_clock_ms: 1_000,
            window_activations: 0,
            quit_requested: false,
            installed_addons: Vec::new(),
            sim_browser_history: Vec::new(),
            sim_browser_index: None,
            sim_browser_console_logs: Vec::new(),
            sim_browser_network_logs: Vec::new(),
        })
    }

    /// Records a simulated remote Host connection status reported by `get_state`.
    pub fn set_host_connection_status(&mut self, host_id: HostId, status: HostConnectionStatus) {
        self.host_connection_statuses.insert(host_id, status);
    }

    /// Sets the simulated `tmux_hosts_synced` readiness flag reported by `get_state`.
    pub fn set_tmux_hosts_synced(&mut self, synced: bool) {
        self.tmux_hosts_synced = synced;
    }

    /// Updates the simulated AC/battery and external-display hardware environment.
    pub fn set_power_environment(
        &mut self,
        environment: PowerEnvironment,
    ) -> Result<(), CoreError> {
        self.power_sim.set_environment(environment)?;
        let _ = self.keep_alive.refresh_environment()?;
        Ok(())
    }

    /// Returns a reference to the underlying `SimPowerAssertion` adapter for fault-injection tests.
    pub fn power_sim(&self) -> &SimPowerAssertion {
        &self.power_sim
    }

    /// Sets the simulated top-level `last_error` banner reported by `get_state`.
    pub fn set_last_error(&mut self, error: Option<String>) {
        self.last_error = error;
    }

    /// Sets the simulated active Session repository used by `TicketFilter::CurrentRepo`.
    pub fn set_current_repo(&mut self, repo: Option<RepoSlug>) {
        self.current_repo = repo;
    }

    /// Replaces the simulated `[agents.*]` profile registry used by dispatch commands and launcher previews.
    pub fn set_agent_registry(&mut self, registry: AgentRegistry) {
        self.agent_registry = registry;
    }

    /// Replaces the simulated `[mux.apps.<id>]` launchers exposed by `list_configured_apps` and `launch_configured_app`.
    pub fn set_configured_apps(&mut self, apps: Vec<ConfiguredMuxApp>) {
        self.configured_apps = apps;
    }

    /// Replaces the simulated workspace presets exposed by `list_presets`, `launch_preset`, and `save_preset`.
    pub fn set_workspace_presets(&mut self, presets: Vec<WorkspacePreset>) {
        self.workspace_presets = presets
            .into_iter()
            .map(|preset| (preset.slug.clone(), preset))
            .collect();
    }

    /// Returns how many times a control command requested foreground window activation.
    pub const fn window_activation_count(&self) -> u64 {
        self.window_activations
    }

    /// Returns `true` if `ControlCommand::Quit` has been executed on this simulated server.
    pub const fn quit_requested(&self) -> bool {
        self.quit_requested
    }

    /// Increments the simulated foreground window activation telemetry counter, clamping at `u64::MAX` (`PROG-072`, `RULE-027`).
    fn record_window_activation(&mut self) {
        self.window_activations = self.window_activations.saturating_add(1);
    }

    /// Returns a read-only reference to the simulated `CockpitRuntime`.
    pub fn runtime(&self) -> &CockpitRuntime<SimSessionBackend, SimTerminalBackend> {
        &self.runtime
    }

    /// Returns a mutable reference to the simulated `CockpitRuntime`.
    pub fn runtime_mut(&mut self) -> &mut CockpitRuntime<SimSessionBackend, SimTerminalBackend> {
        &mut self.runtime
    }

    /// Returns a read-only reference to the simulated `BuddyStateController`.
    pub fn buddies(&self) -> &BuddyStateController {
        &self.buddies
    }

    /// Returns a mutable reference to the simulated `AssetRegistry`.
    pub fn assets_mut(&mut self) -> &mut AssetRegistry {
        &mut self.assets
    }

    /// Returns the currently active `ThemeColors`.
    pub const fn theme_colors(&self) -> ThemeColors {
        self.theme_colors
    }

    /// Sets the simulated macOS `CGWindowID` for the main cockpit window (`get_state` / screenshot tests).
    pub fn set_main_window_id(&mut self, window_id: Option<u32>) {
        self.main_window_id = window_id;
    }

    /// Builds a `SettingsStateSnapshot` reflecting current simulated preferences and Session override counts.
    fn settings_state_snapshot(&self) -> SettingsStateSnapshot {
        let controller = self.runtime.controller();
        let session_override_count = controller
            .sessions()
            .iter()
            .filter(|session| self.buddies.has_sprite_override(session.id))
            .count();
        SettingsStateSnapshot {
            theme_preset: self.theme_preset,
            custom_palette_id: self.custom_palette_id.clone(),
            attention_color: self.app_settings.attention_color,
            effective_attention_color: self.theme_colors.status_attention,
            icon_pack: self.buddies.active_pack(),
            active_custom_buddy_id: self.buddies.active_custom_buddy_id().map(str::to_string),
            show_inline_buddies: controller.is_panel_visible(PanelSlot::BuddiesSliver),
            default_sidebar_mode: self.app_settings.default_sidebar_mode,
            terminal_font_size_px: clamp_terminal_font_size_px(
                self.app_settings.terminal.font_size_px,
            ),
            terminal: self.app_settings.terminal.sanitized(),
            ambient_visible: self.ambient.is_visible(),
            ambient_preset: self.ambient.preset(),
            custom_ambient_id: self.ambient.custom_ambient_id().map(str::to_string),
            dangerously_skip_permissions: self.app_settings.dangerously_skip_permissions,
            confirm_close_session: self.app_settings.confirm_close_session,
            keep_alive_enabled: self.app_settings.keep_alive_enabled,
            debug_mode: self.app_settings.debug_mode,
            notifications: self.app_settings.notifications,
            status_bar: self.app_settings.status_bar,
            session_override_count,
            speak_tab_mode: self.app_settings.speak_tab_mode,
            control_tile_hidden: self.app_settings.control_tile_hidden,
            active_local_pack_id: self.buddies.active_local_pack_id().map(str::to_string),
            installed_addons: self.installed_addons.clone(),
        }
    }

    /// Opens or focuses the `mux` Settings webview Session for `tab`, closing `mux` Sessions on other routes.
    fn open_sim_mux_settings(&mut self, tab: Option<SettingsTab>) -> Result<(), CoreError> {
        let (target, stale) = plan_mux_settings_open(self.runtime.controller(), tab);
        for id in stale {
            self.runtime.close_session(id)?;
        }
        self.runtime.open_webview_session(target)?;
        self.center_view = CenterStageView::Terminal;
        Ok(())
    }

    /// Builds a `UiStateSnapshot` reflecting current simulated overlays, modals, Sidebar mode, and right-drawer tab.
    fn ui_state_snapshot(&self) -> UiStateSnapshot {
        let (settings_open, settings_tab) = mux_settings_ui_state(self.runtime.controller());
        let kanban_open =
            is_built_in_surface_active(self.runtime.controller(), MuxBuiltInSurface::Kanban);
        let ambient_picker_open =
            is_built_in_surface_active(self.runtime.controller(), MuxBuiltInSurface::Ambient);
        let session_tracker_open = is_built_in_surface_active(
            self.runtime.controller(),
            MuxBuiltInSurface::SessionTracker,
        );
        UiStateSnapshot {
            settings_open,
            settings_tab,
            kanban_open,
            ticket_detail_id: kanban_open.then(|| self.ticket_detail_id.clone()).flatten(),
            command_palette_open: self.command_palette_open,
            icon_picker_open: self.icon_picker_open,
            ambient_picker_open,
            system_monitor_open: is_built_in_surface_active(
                self.runtime.controller(),
                MuxBuiltInSurface::SystemMonitor,
            ),
            session_tracker_open,
            runbook_popover_ticket_id: self.runbook_popover_ticket_id.clone(),
            debug_hud_open: self.debug_hud_open,
            sidebar_mode: self.sidebar_mode,
            right_tab: self.runtime.controller().active_right_drawer_tab(),
        }
    }

    /// Builds a `WindowsStateSnapshot` reflecting current simulated `CGWindowID`s.
    fn windows_state_snapshot(&self) -> WindowsStateSnapshot {
        WindowsStateSnapshot {
            main_window_id: self.main_window_id,
            settings_window_id: self
                .main_window_id
                .filter(|_| mux_settings_ui_state(self.runtime.controller()).0),
        }
    }

    /// Replaces the simulated open Ticket records and syncs them into `CockpitController`.
    pub fn set_tickets(&mut self, records: Vec<TicketRecord>) {
        self.ticket_records = records;
        self.sync_tickets();
    }

    /// Updates the simulated Ticket sync lifecycle phase and last-synced timestamp for `get_state` tests.
    pub fn set_tickets_sync_state(
        &mut self,
        phase: TicketSyncPhase,
        last_synced_at_ms: Option<u64>,
    ) {
        self.tickets_sync_phase = phase;
        self.tickets_last_synced_at_ms = last_synced_at_ms;
    }

    /// Builds the current simulated `TicketsStateSnapshot` for `get_state` and `set_ticket_filter`.
    fn tickets_state_snapshot(&self) -> TicketsStateSnapshot {
        let linked = self.runtime.controller().linked_sessions_by_ticket();
        let grouped = group_tickets(
            &self.ticket_records,
            &linked,
            self.ticket_filter,
            self.current_repo.as_ref(),
        );
        let mut watched_repos: Vec<RepoSlug> = Vec::new();
        for record in &self.ticket_records {
            if !watched_repos.contains(&record.repository) {
                watched_repos.push(record.repository.clone());
            }
        }
        if let Some(current) = &self.current_repo
            && !watched_repos.contains(current)
        {
            watched_repos.push(current.clone());
        }
        let visible_tickets = grouped
            .frontier
            .iter()
            .chain(grouped.active.iter())
            .chain(grouped.blocked.iter())
            .map(|t| t.record.to_domain_ticket(t.state, t.linked_session_id))
            .collect();
        let dispatch_launcher = self.dispatch_launcher.as_ref().map_or_else(
            DispatchLauncherSnapshot::default,
            SimDispatchLauncher::snapshot,
        );
        let (sync_completed, sync_total, syncing_repo) = self.tickets_sync_phase.progress();
        let refresh_in_flight = matches!(
            self.tickets_sync_phase,
            TicketSyncPhase::DiscoveringRepos { .. } | TicketSyncPhase::SyncingRepos { .. }
        );
        TicketsStateSnapshot {
            filter: self.ticket_filter,
            current_repo: self.current_repo.clone(),
            watched_repos,
            loading: self.tickets_sync_phase.is_syncing(),
            refresh_in_flight,
            sync_phase: self.tickets_sync_phase.clone(),
            sync_completed,
            sync_total,
            syncing_repo: syncing_repo.cloned(),
            last_synced_at_ms: self.tickets_last_synced_at_ms,
            config_error: None,
            status_error: self.tickets_status_error.clone(),
            visible_tickets,
            frontier_count: grouped.frontier.len(),
            active_count: grouped.active.len(),
            blocked_count: grouped.blocked.len(),
            dispatch_launcher,
        }
    }

    /// Builds the current simulated `ArtifactStateSnapshot` for `get_state`.
    fn artifact_state_snapshot(&self) -> ArtifactStateSnapshot {
        let panel_visible = self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::Artifact);
        let active_session_discovered_count = self.runtime.active_session_artifact_count();
        let total_discovered_count = self.runtime.total_discovered_artifact_count();
        let mut discovered = self.runtime.all_discovered_artifacts();
        discovered.truncate(MAX_CONTROL_STATE_DISCOVERED_ARTIFACTS);
        match &self.active_artifact {
            Some(active) => ArtifactStateSnapshot {
                open: true,
                panel_visible,
                kind: Some(active.kind),
                title: Some(active.title.clone()),
                url: Some(active.url.clone()),
                root_dir: active.root_dir.clone(),
                entry_relative_path: active.entry_relative_path.clone(),
                revision: active.revision,
                active_wasm_panel_id: self.active_wasm_id.clone(),
                error: self.artifact_error.clone(),
                active_session_discovered_count,
                total_discovered_count,
                discovered,
            },
            None => ArtifactStateSnapshot {
                open: false,
                panel_visible,
                kind: None,
                title: None,
                url: None,
                root_dir: None,
                entry_relative_path: None,
                revision: None,
                active_wasm_panel_id: self.active_wasm_id.clone(),
                error: self.artifact_error.clone(),
                active_session_discovered_count,
                total_discovered_count,
                discovered,
            },
        }
    }

    /// Opens or reloads a validated Artifact in `SimControlServer`, updating drawer side effects and
    /// metadata atomically while saturating the simulated revision counter at `u64::MAX` (`RULE-027`, `PROG-072`).
    fn record_sim_opened_artifact(
        &mut self,
        resolved: &crate::artifacts::ResolvedArtifact,
        display_title: String,
        active_wasm_id: Option<String>,
    ) -> Result<(String, Option<u64>), ControlError> {
        let kind = resolved.kind();
        let resolved_url = match resolved {
            crate::artifacts::ResolvedArtifact::Url { url } => url.clone(),
            _ => format!("http://127.0.0.1:0/{}", resolved.display_label()),
        };
        let revision = if kind == ArtifactKind::LiveUrl {
            None
        } else {
            self.artifact_revision = self.artifact_revision.saturating_add(1);
            Some(self.artifact_revision)
        };
        self.runtime.set_panel_visible(PanelSlot::Artifact, true)?;
        self.sync_sim_drawer_side_effects();
        self.active_wasm_id = active_wasm_id;
        self.active_artifact = Some(SimActiveArtifact {
            kind,
            title: display_title,
            url: resolved_url.clone(),
            root_dir: resolved
                .root_dir()
                .map(|path| path.to_string_lossy().into_owned()),
            entry_relative_path: resolved.entry_relative_path().map(ToOwned::to_owned),
            revision,
        });
        self.artifact_error = None;
        Ok((resolved_url, revision))
    }

    /// Reconciles simulated right-drawer side effects when the Tickets tab is hidden.
    fn sync_sim_drawer_side_effects(&mut self) {
        if !self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::Tickets)
        {
            self.dispatch_launcher = None;
        }
    }

    /// Resolves a default Host ID for simulated Ticket dispatch when none is specified.
    fn default_dispatch_host_id(&self) -> HostId {
        let preferred = HostId::new(DEFAULT_DISPATCH_HOST);
        if self
            .runtime
            .controller()
            .hosts()
            .iter()
            .any(|host| host.id == preferred)
        {
            preferred
        } else {
            self.runtime
                .controller()
                .hosts()
                .first()
                .map_or(preferred, |host| host.id.clone())
        }
    }

    /// Spawns and links a simulated Session for a prepared `DispatchPlan`, applying `dangerously_skip_permissions` and rolling back on failure.
    fn finish_sim_dispatch(&mut self, plan: DispatchPlan) -> Result<JsonValue, ControlError> {
        let effective_args = self.agent_registry.apply_skip_permissions_flag(
            &plan.agent_profile,
            plan.agent_args.clone(),
            self.app_settings.dangerously_skip_permissions,
        );
        let session_id = self.runtime.spawn_session(
            &plan.host_id,
            plan.session_title.clone(),
            Some(plan.agent_command.clone()),
            effective_args,
            Some(plan.worktree_path.clone()),
        )?;
        if !plan.session_title.trim().is_empty() {
            self.runtime.set_session_user_named(session_id, true)?;
        }
        if let Err(err) = self.runtime.link_session_to_ticket(
            session_id,
            plan.ticket_id.clone(),
            Some(plan.buddy_note.clone()),
        ) {
            let _ = self.runtime.close_session(session_id);
            return Err(ControlError::Core(err));
        }
        if self
            .dispatch_launcher
            .as_ref()
            .is_some_and(|launcher| launcher.ticket.id == plan.ticket_id)
        {
            self.dispatch_launcher = None;
        }
        self.sync_tickets();
        Ok(serialize_dispatch_result(session_id, &plan))
    }

    /// Regroups `ticket_records` against current Session links and syncs them into the simulated `CockpitRuntime`.
    fn sync_tickets(&mut self) {
        let linked = self.runtime.controller().linked_sessions_by_ticket();
        let grouped = group_tickets(
            &self.ticket_records,
            &linked,
            TicketFilter::AllWatchedRepos,
            None,
        );
        let domain_tickets = grouped
            .frontier
            .iter()
            .chain(grouped.active.iter())
            .chain(grouped.blocked.iter())
            .map(|t| t.record.to_domain_ticket(t.state, t.linked_session_id))
            .collect();
        self.runtime.sync_tickets(domain_tickets);
    }
}

#[cfg(any(test, feature = "sim"))]
impl ControlServer for SimControlServer {
    fn execute(&mut self, command: ControlCommand) -> Result<JsonValue, ControlError> {
        match command {
            ControlCommand::GetState => {
                let controller = self.runtime.controller();
                let keep_alive_summary = self
                    .keep_alive
                    .summary(controller.hosts(), controller.sessions());
                let artifact = self.artifact_state_snapshot();
                let tickets = self.tickets_state_snapshot();
                let settings = self.settings_state_snapshot();
                let ui = self.ui_state_snapshot();
                let windows = self.windows_state_snapshot();
                let mut host_statuses = BTreeMap::new();
                for host in controller.hosts() {
                    let status = self
                        .host_connection_statuses
                        .get(&host.id)
                        .cloned()
                        .unwrap_or(match host.kind {
                            HostKind::Local => HostConnectionStatus::Local,
                            HostKind::RemoteSsh { .. } => HostConnectionStatus::Connected,
                        });
                    host_statuses.insert(host.id.clone(), status);
                }
                let snapshot = CockpitStateSnapshot {
                    controller,
                    buddies: &self.buddies,
                    now_ms: 0,
                    host_statuses: &host_statuses,
                    tmux_hosts_synced: self.tmux_hosts_synced,
                    theme_preset: self.theme_preset,
                    theme_colors: self.theme_colors,
                    settings: &settings,
                    ui: &ui,
                    windows: &windows,
                    wasm_panels: &self.wasm_panels,
                    active_wasm_panel_id: self.active_wasm_id.as_deref(),
                    keep_alive_summary: &keep_alive_summary,
                    keep_alive_popover_open: false,
                    keep_alive_error: self.keep_alive_error.as_deref(),
                    artifact: &artifact,
                    center_view: &self.effective_center_view(),
                    tickets: &tickets,
                    last_error: self.last_error.as_deref(),
                };
                Ok(serialize_cockpit_state(&snapshot))
            }
            ControlCommand::GetSettings => Ok(serialize_settings_state_payload(
                &self.settings_state_snapshot(),
            )),
            ControlCommand::GetRecentLogs { limit, level } => {
                Ok(build_recent_logs_payload(limit, level))
            }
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
                debug_mode,
                notifications,
                status_bar,
                terminal,
                reset_terminal_defaults,
                speak_tab_mode,
                control_tile_hidden,
                local_buddy_pack,
            } => {
                let resolved_local_pack = match local_buddy_pack {
                    Some(ref pack_id) => {
                        let unlocked = self.app_settings.easter_egg_packs_unlocked;
                        let asset = self
                            .assets
                            .pack(pack_id)
                            .filter(|pack| !pack.hidden || unlocked)
                            .ok_or_else(|| {
                                ControlError::Asset(AssetError::NotFound {
                                    category: crate::assets::AssetCategory::Buddy,
                                    id: pack_id.clone(),
                                })
                            })?;
                        Some(asset.to_pack(sim_decode_png_placeholder)?)
                    }
                    None => None,
                };
                if let Some(ref custom_id) = custom_palette_id
                    && self.assets.palette(custom_id).is_none()
                {
                    return Err(ControlError::InvalidParams {
                        tool: "update_settings".into(),
                        message: format!(
                            "unknown theme preset `{custom_id}` (expected owo-brass, midnight, nord, gruvbox, catppuccin, tokyo_night, monochrome_dark, slate-light, monochrome_light, or a saved custom palette id)"
                        ),
                    });
                }
                if let Some(ref custom_id) = custom_ambient_id
                    && self.assets.ambient(custom_id).is_none()
                {
                    return Err(ControlError::InvalidParams {
                        tool: "update_settings".into(),
                        message: format!(
                            "unknown ambient preset `{custom_id}` (expected harmonic_ribbons, topographic_isolines, constellation_telemetry, precision_oscilloscope, architectural_horizon, watchmaker_orbital_arcs, or a saved custom ambient id)"
                        ),
                    });
                }
                let resolved_custom_buddy = match custom_buddy_id {
                    Some(Some(ref buddy_id)) => {
                        let asset = self.assets.buddy(buddy_id).ok_or_else(|| {
                            ControlError::Asset(AssetError::NotFound {
                                category: crate::assets::AssetCategory::Buddy,
                                id: buddy_id.clone(),
                            })
                        })?;
                        Some(Some(asset.to_character(sim_decode_png_placeholder)?))
                    }
                    Some(None) => Some(None),
                    None => None,
                };
                if let Some(keep_alive) = keep_alive_enabled {
                    if keep_alive {
                        self.keep_alive.enable()?;
                        if let Err(err) = self.keep_alive.refresh_environment() {
                            self.keep_alive_error = Some(err.to_string());
                        } else {
                            self.keep_alive_error = None;
                        }
                    } else {
                        self.keep_alive.disable()?;
                        self.keep_alive_error = None;
                    }
                    self.app_settings.keep_alive_enabled = keep_alive;
                }
                if let Some(next_attention) = attention_color {
                    self.app_settings.attention_color = next_attention.to_option();
                }
                if let Some(custom_id) = custom_palette_id {
                    if let Some(palette) = self.assets.palette(&custom_id) {
                        self.custom_palette_id = Some(custom_id);
                        self.theme_colors = palette
                            .colors
                            .with_attention_color(self.app_settings.attention_color);
                    }
                } else if let Some(next_preset) = theme_preset {
                    self.theme_preset = next_preset;
                    self.app_settings.theme_preset = next_preset;
                    self.custom_palette_id = None;
                    self.theme_colors =
                        ThemeColors::resolve(self.theme_preset, self.app_settings.attention_color);
                } else if attention_color.is_some() {
                    let base = self
                        .custom_palette_id
                        .as_deref()
                        .and_then(|id| self.assets.palette(id))
                        .map_or_else(
                            || ThemeColors::from_preset(self.theme_preset),
                            |palette| palette.colors,
                        );
                    self.theme_colors =
                        base.with_attention_color(self.app_settings.attention_color);
                }
                if let Some(pack) = icon_pack {
                    self.buddies.set_active_pack(pack);
                    self.app_settings.icon_pack = pack;
                }
                if let Some(maybe_character) = resolved_custom_buddy {
                    self.buddies.set_active_custom_buddy(maybe_character);
                }
                if apply_to_all {
                    self.buddies.clear_all_sprite_overrides();
                }
                if let Some(visible) = show_inline_buddies {
                    self.runtime
                        .set_panel_visible(PanelSlot::BuddiesSliver, visible)?;
                    self.app_settings.show_inline_buddies = visible;
                    if !visible {
                        self.icon_picker_open = false;
                    }
                }
                if let Some(mode) = default_sidebar_mode {
                    self.app_settings.default_sidebar_mode = mode;
                    self.sidebar_mode = mode.to_sidebar_mode();
                }
                if reset_terminal_defaults {
                    self.app_settings.terminal = TerminalSettings::default();
                    self.app_settings.terminal_font_size_px =
                        self.app_settings.terminal.font_size_px;
                }
                if !terminal.is_empty() {
                    self.app_settings.terminal.apply_update(&terminal);
                    self.app_settings.terminal = self.app_settings.terminal.sanitized();
                    self.app_settings.terminal_font_size_px =
                        self.app_settings.terminal.font_size_px;
                }
                if let Some(font_px) = terminal_font_size_px {
                    let clamped = clamp_terminal_font_size_px(font_px);
                    self.app_settings.terminal_font_size_px = clamped;
                    self.app_settings.terminal.font_size_px = clamped;
                }
                let vt_config = self.app_settings.terminal.to_vt_config(&self.theme_colors);
                self.runtime.apply_terminal_config(vt_config);
                self.runtime
                    .set_option_as_alt(self.app_settings.terminal.macos_option_as_alt);
                if let Some(visible) = ambient_visible {
                    self.ambient.set_visible(visible);
                }
                if let Some(custom_id) = custom_ambient_id {
                    self.ambient.set_custom_ambient_id(Some(custom_id));
                } else if let Some(preset) = ambient_preset {
                    self.ambient.set_preset(preset);
                }
                if let Some(skip_permissions) = dangerously_skip_permissions {
                    self.app_settings.dangerously_skip_permissions = skip_permissions;
                }
                if let Some(confirm_close) = confirm_close_session {
                    self.app_settings.confirm_close_session = confirm_close;
                }
                if let Some(enabled) = debug_mode {
                    self.app_settings.debug_mode = enabled;
                    self.runtime.set_debug_mode(enabled);
                    if !enabled {
                        self.debug_hud_open = false;
                    }
                }
                if !notifications.is_empty() {
                    notifications.apply_to(&mut self.app_settings.notifications);
                    self.toasts.on_settings_updated(
                        &self.app_settings.notifications,
                        self.sim_toast_clock_ms,
                    );
                }
                if !status_bar.is_empty() {
                    status_bar.apply_to(&mut self.app_settings.status_bar);
                }
                if let Some(mode) = speak_tab_mode {
                    self.app_settings.speak_tab_mode = mode;
                    self.app_settings.speak_transcripts_tab = mode == SpeakTabMode::Always;
                }
                if let Some(hidden) = control_tile_hidden {
                    self.app_settings.control_tile_hidden = hidden;
                }
                if let Some(pack) = resolved_local_pack {
                    self.buddies.set_active_local_pack(Some(pack));
                }
                Ok(serialize_settings_state_payload(
                    &self.settings_state_snapshot(),
                ))
            }
            ControlCommand::AddRemoteHost { config } => {
                self.runtime.register_host(config.to_host())?;
                Ok(sim_ok_payload("host_id", config.id.as_str()))
            }
            ControlCommand::RemoveRemoteHost { host_id } => {
                let is_remote = self.runtime.controller().hosts().iter().any(|host| {
                    host.id == host_id && matches!(host.kind, HostKind::RemoteSsh { .. })
                });
                if !is_remote {
                    return Err(ControlError::InvalidParams {
                        tool: "remove_remote_host".into(),
                        message: format!("remote Host `{host_id}` is not registered"),
                    });
                }
                self.runtime.unregister_remote_host(&host_id)?;
                Ok(sim_ok_payload("host_id", host_id.as_str()))
            }
            ControlCommand::ManageAddon { addon, action } => {
                self.installed_addons.retain(|existing| *existing != addon);
                if action == AddonLifecycleAction::Install {
                    self.installed_addons.push(addon);
                }
                Ok(sim_ok_payload("started", action.slug()))
            }
            ControlCommand::ListTerminalThemes => Ok(serialize_terminal_themes_payload(
                self.app_settings.terminal.ansi_palette_preset,
            )),
            ControlCommand::ImportGhosttyConfig {
                path,
                content,
                dry_run,
            } => {
                let (source, update, report) =
                    resolve_and_parse_ghostty_import(path.as_deref(), content.as_deref())?;
                if dry_run {
                    let mut preview = self.settings_state_snapshot();
                    preview.terminal.apply_update(&update);
                    preview.terminal = preview.terminal.sanitized();
                    preview.terminal_font_size_px = preview.terminal.font_size_px;
                    return Ok(serialize_ghostty_import_payload(
                        false, &source, &report, &preview,
                    ));
                }
                self.app_settings.terminal.apply_update(&update);
                self.app_settings.terminal = self.app_settings.terminal.sanitized();
                self.app_settings.terminal_font_size_px = self.app_settings.terminal.font_size_px;
                let vt_config = self.app_settings.terminal.to_vt_config(&self.theme_colors);
                self.runtime.apply_terminal_config(vt_config);
                self.runtime
                    .set_option_as_alt(self.app_settings.terminal.macos_option_as_alt);
                Ok(serialize_ghostty_import_payload(
                    true,
                    &source,
                    &report,
                    &self.settings_state_snapshot(),
                ))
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
                    return Err(ControlError::ExecutionFailed(format!(
                        "session {sid} does not exist"
                    )));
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
                self.sim_toast_clock_ms = self.sim_toast_clock_ms.saturating_add(100);
                let outcome = self.toasts.push(
                    request,
                    &self.app_settings.notifications,
                    self.sim_toast_clock_ms,
                    &mut self.bell,
                );
                let created = outcome.toast_id.and_then(|id| self.toasts.get(id));
                Ok(serialize_send_toast_payload(
                    outcome,
                    created,
                    self.toasts.toasts().len(),
                ))
            }
            ControlCommand::DismissToasts { toast_id } => {
                let dismissed = match toast_id {
                    Some(id) => usize::from(self.toasts.dismiss(id)),
                    None => self.toasts.dismiss_all(),
                };
                Ok(serialize_dismiss_toasts_payload(
                    dismissed,
                    self.toasts.toasts().len(),
                ))
            }
            ControlCommand::NavigateUi { target } => {
                let target_name = target.target_wire_name();
                let action_name = target.action_wire_name();
                match target {
                    UiNavigationTarget::Settings { open, tab } => {
                        if open {
                            self.open_sim_mux_settings(tab)?;
                        } else {
                            for id in mux_settings_session_ids(self.runtime.controller()) {
                                self.runtime.close_session(id)?;
                            }
                        }
                    }
                    UiNavigationTarget::Kanban { open } => {
                        if open {
                            self.command_palette_open = false;
                            self.command_palette_query = None;
                            self.ticket_detail_id = None;
                            self.icon_picker_open = false;
                            self.runbook_popover_ticket_id = None;
                            self.runtime
                                .open_built_in_webview_session(MuxBuiltInSurface::Kanban)?;
                            self.center_view = CenterStageView::Terminal;
                        } else {
                            self.ticket_detail_id = None;
                            self.runbook_popover_ticket_id = None;
                            for id in built_in_surface_session_ids(
                                self.runtime.controller(),
                                MuxBuiltInSurface::Kanban,
                            ) {
                                self.runtime.close_session(id)?;
                            }
                        }
                    }
                    UiNavigationTarget::TicketDetail { open, ticket_id } => {
                        if open {
                            let id = ticket_id.ok_or_else(|| ControlError::InvalidParams {
                                tool: "navigate_ui".into(),
                                message: "missing required `ticket_id` for ticket_detail open"
                                    .into(),
                            })?;
                            if !self.ticket_records.iter().any(|record| record.id == id) {
                                return Err(ControlError::Core(CoreError::UnknownTicket(id)));
                            }
                            self.command_palette_open = false;
                            self.command_palette_query = None;
                            self.icon_picker_open = false;
                            self.runbook_popover_ticket_id = None;
                            self.runtime
                                .open_built_in_webview_session(MuxBuiltInSurface::Kanban)?;
                            self.center_view = CenterStageView::Terminal;
                            self.ticket_detail_id = Some(id);
                        } else {
                            self.ticket_detail_id = None;
                            self.runbook_popover_ticket_id = None;
                        }
                    }
                    UiNavigationTarget::CommandPalette { open, query } => {
                        if open {
                            self.icon_picker_open = false;
                            self.runbook_popover_ticket_id = None;
                            self.command_palette_open = true;
                            self.command_palette_query = query;
                        } else {
                            self.command_palette_open = false;
                            self.command_palette_query = None;
                        }
                    }
                    UiNavigationTarget::IconPicker { open, session_id } => {
                        if open {
                            let _target_session = resolve_target_session_id(
                                self.runtime.controller(),
                                session_id,
                                "no active session for icon picker",
                            )?;
                            self.command_palette_open = false;
                            self.command_palette_query = None;
                            self.runbook_popover_ticket_id = None;
                            self.icon_picker_open = true;
                        } else {
                            self.icon_picker_open = false;
                        }
                    }
                    UiNavigationTarget::AmbientPicker { open } => {
                        if open {
                            self.command_palette_open = false;
                            self.command_palette_query = None;
                            self.icon_picker_open = false;
                            self.runbook_popover_ticket_id = None;
                            self.runtime
                                .open_built_in_webview_session(MuxBuiltInSurface::Ambient)?;
                            self.center_view = CenterStageView::Terminal;
                        } else {
                            for id in built_in_surface_session_ids(
                                self.runtime.controller(),
                                MuxBuiltInSurface::Ambient,
                            ) {
                                self.runtime.close_session(id)?;
                            }
                        }
                    }
                    UiNavigationTarget::SystemMonitor { open } => {
                        if open {
                            self.command_palette_open = false;
                            self.command_palette_query = None;
                            self.icon_picker_open = false;
                            self.runbook_popover_ticket_id = None;
                            self.runtime
                                .open_built_in_webview_session(MuxBuiltInSurface::SystemMonitor)?;
                            self.center_view = CenterStageView::Terminal;
                        } else {
                            for id in built_in_surface_session_ids(
                                self.runtime.controller(),
                                MuxBuiltInSurface::SystemMonitor,
                            ) {
                                self.runtime.close_session(id)?;
                            }
                        }
                    }
                    UiNavigationTarget::SessionTracker { open } => {
                        if open {
                            self.command_palette_open = false;
                            self.command_palette_query = None;
                            self.icon_picker_open = false;
                            self.runbook_popover_ticket_id = None;
                            self.runtime
                                .open_built_in_webview_session(MuxBuiltInSurface::SessionTracker)?;
                            self.center_view = CenterStageView::Terminal;
                        } else {
                            for id in built_in_surface_session_ids(
                                self.runtime.controller(),
                                MuxBuiltInSurface::SessionTracker,
                            ) {
                                self.runtime.close_session(id)?;
                            }
                        }
                    }
                    UiNavigationTarget::RunbookPopover { open, ticket_id } => {
                        if open {
                            let id = ticket_id.ok_or_else(|| ControlError::InvalidParams {
                                tool: "navigate_ui".into(),
                                message: "missing required `ticket_id` for runbook_popover open"
                                    .into(),
                            })?;
                            let record = self
                                .ticket_records
                                .iter()
                                .find(|candidate| candidate.id == id)
                                .ok_or_else(|| {
                                    ControlError::Core(CoreError::UnknownTicket(id.clone()))
                                })?;
                            if record.runbook_step_progress().is_none() {
                                return Err(ControlError::InvalidParams {
                                    tool: "navigate_ui".into(),
                                    message: format!("ticket `{id}` has no runbook step label"),
                                });
                            }
                            self.icon_picker_open = false;
                            self.runbook_popover_ticket_id = Some(id);
                        } else {
                            self.runbook_popover_ticket_id = None;
                        }
                    }
                    UiNavigationTarget::DebugHud { open } => {
                        if !self.app_settings.debug_mode {
                            return Err(ControlError::ExecutionFailed(
                                DEBUG_MODE_REQUIRED_ERROR.into(),
                            ));
                        }
                        self.debug_hud_open = open;
                    }
                    UiNavigationTarget::SidebarMode(mode) => {
                        self.sidebar_mode = mode;
                    }
                    UiNavigationTarget::RightTab(tab) => {
                        self.runtime.select_right_drawer_tab(tab)?;
                        self.sync_sim_drawer_side_effects();
                    }
                    UiNavigationTarget::BorderlessFullScreen { enabled: _ } => {}
                }
                let ui = self.ui_state_snapshot();
                let windows = self.windows_state_snapshot();
                Ok(serialize_navigate_ui_payload(
                    target_name,
                    action_name,
                    &ui,
                    &windows,
                ))
            }
            ControlCommand::ToggleDebugHud { open } => {
                if !self.app_settings.debug_mode {
                    return Err(ControlError::ExecutionFailed(
                        DEBUG_MODE_REQUIRED_ERROR.into(),
                    ));
                }
                self.debug_hud_open = open.unwrap_or(!self.debug_hud_open);
                let ui = self.ui_state_snapshot();
                let windows = self.windows_state_snapshot();
                Ok(serialize_debug_hud_toggle_payload(
                    self.app_settings.debug_mode,
                    self.debug_hud_open,
                    &ui,
                    &windows,
                ))
            }
            ControlCommand::RunDebugBenchmark => {
                if !self.app_settings.debug_mode {
                    return Err(ControlError::ExecutionFailed(
                        DEBUG_MODE_REQUIRED_ERROR.into(),
                    ));
                }
                let size = TerminalSize::new(
                    SIM_TERMINAL_COLS,
                    SIM_TERMINAL_ROWS,
                    SIM_CELL_WIDTH_PX,
                    SIM_CELL_HEIGHT_PX,
                )
                .map_err(|err| ControlError::ExecutionFailed(err.to_string()))?;
                let mut vt = SimTerminalBackend::new(size);
                Ok(run_debug_benchmark_suite(&mut vt).to_json())
            }
            ControlCommand::CaptureScreenshot {
                window,
                open,
                output,
            } => {
                let window_id = match window {
                    ScreenshotWindow::Main => self.main_window_id.ok_or_else(|| {
                        ControlError::ExecutionFailed("main OwO Mux window id unavailable".into())
                    })?,
                    ScreenshotWindow::Settings => {
                        if !mux_settings_ui_state(self.runtime.controller()).0 {
                            if !open {
                                return Err(ControlError::ExecutionFailed(
                                    "Settings is not open; pass `open: true` or open Settings first".into(),
                                ));
                            }
                            self.open_sim_mux_settings(None)?;
                        }
                        self.main_window_id.ok_or_else(|| {
                            ControlError::ExecutionFailed(
                                "main OwO Mux window id unavailable".into(),
                            )
                        })?
                    }
                };
                let resolved_path = output.unwrap_or_else(|| {
                    format!(
                        "/home/user/Library/Caches/owo-mux/screenshots/owo-mux-{}-sim.png",
                        window.as_str()
                    )
                });
                let mut out = BTreeMap::new();
                out.insert("window".into(), JsonValue::String(window.as_str().into()));
                out.insert("window_id".into(), JsonValue::Integer(i64::from(window_id)));
                out.insert("path".into(), JsonValue::String(resolved_path));
                out.insert("bytes".into(), JsonValue::Integer(8));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::ListPanels => Ok(serialize_panels_payload(
                self.runtime.controller().panels(),
                &self.wasm_panels,
                self.active_wasm_id.as_deref(),
            )),
            ControlCommand::TogglePanel { slot } => {
                let visible = self.runtime.toggle_panel(slot)?;
                self.sync_sim_drawer_side_effects();
                let mut out = BTreeMap::new();
                out.insert("slot".into(), JsonValue::String(slot.as_str().into()));
                out.insert("visible".into(), JsonValue::Bool(visible));
                out.insert(
                    "layout".into(),
                    serialize_layout_payload(self.runtime.controller()),
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::ResetLayout => {
                let layout = apply_layout_to_runtime(
                    &mut self.runtime,
                    Some(LayoutPreset::Default),
                    None,
                    None,
                    None,
                    None,
                )?;
                self.last_error = None;
                self.sync_sim_drawer_side_effects();
                Ok(layout)
            }
            ControlCommand::OpenArtifact { target, title } => {
                let resolved = match ArtifactResolver::route_open_target(&target)? {
                    ArtifactOpenRoute::InApp(resolved) => resolved,
                    ArtifactOpenRoute::DefaultBrowser(url) => {
                        return Ok(open_artifact_in_browser_response(target, title, url));
                    }
                };
                let kind = resolved.kind();
                let display_title = title.unwrap_or_else(|| resolved.display_label());
                let (resolved_url, revision) =
                    self.record_sim_opened_artifact(&resolved, display_title.clone(), None)?;
                if let (Some(root), Some(entry)) =
                    (resolved.root_dir(), resolved.entry_relative_path())
                {
                    self.center_view = CenterStageView::Artifact {
                        path: root.join(entry),
                        title: display_title.clone(),
                    };
                }
                let mut out = BTreeMap::new();
                out.insert("opened".into(), JsonValue::Bool(true));
                out.insert(
                    "kind".into(),
                    JsonValue::String(artifact_kind_wire_name(kind).into()),
                );
                out.insert("target".into(), JsonValue::String(target));
                out.insert("title".into(), JsonValue::String(display_title));
                out.insert("url".into(), JsonValue::String(resolved_url));
                out.insert(
                    "revision".into(),
                    match revision {
                        Some(rev) => JsonValue::Integer(i64::try_from(rev).unwrap_or(i64::MAX)),
                        None => JsonValue::Null,
                    },
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::CloseArtifact => {
                let had_active_artifact = self.active_artifact.take().is_some();
                self.active_wasm_id = None;
                self.artifact_error = None;
                if matches!(self.center_view, CenterStageView::Artifact { .. }) {
                    self.center_view = CenterStageView::Terminal;
                }
                let mut out = BTreeMap::new();
                out.insert("closed".into(), JsonValue::Bool(true));
                out.insert(
                    "had_active_artifact".into(),
                    JsonValue::Bool(had_active_artifact),
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::OpenUiSurface { target } => {
                let (session_id, created) = self.runtime.open_webview_session(target.clone())?;
                self.center_view = CenterStageView::Terminal;
                Ok(open_ui_surface_response(
                    session_id,
                    created,
                    &target,
                    &self.effective_center_view(),
                ))
            }
            ControlCommand::OpenSuite {
                suite,
                workspace,
                folder_name,
            } => {
                let Some(definition) = self.suites_config.resolve(&suite).cloned() else {
                    return Err(ControlError::InvalidParams {
                        tool: "open_suite".into(),
                        message: format!("unknown suite `{suite}`"),
                    });
                };
                let outcome = self
                    .runtime
                    .open_suite(&definition, workspace, folder_name)?;
                self.center_view = CenterStageView::Terminal;
                Ok(open_suite_response(&outcome))
            }
            ControlCommand::CloseUiSurface { surface, all } => {
                let target_ids: Vec<SessionId> = self
                    .runtime
                    .controller()
                    .sessions()
                    .iter()
                    .filter(|session| {
                        session.webview.as_ref().is_some_and(|target| {
                            all || surface
                                .as_deref()
                                .is_some_and(|slug| target.surface.as_str() == slug)
                        })
                    })
                    .map(|session| session.id)
                    .collect();
                let mut closed_count: u64 = 0;
                for session_id in target_ids {
                    self.runtime.close_session(session_id)?;
                    closed_count += 1;
                }
                if all {
                    let had_artifact = matches!(self.center_view, CenterStageView::Artifact { .. })
                        || self.active_artifact.is_some()
                        || self.active_wasm_id.is_some();
                    self.center_view = CenterStageView::Terminal;
                    self.active_artifact = None;
                    self.active_wasm_id = None;
                    if had_artifact {
                        closed_count += 1;
                    }
                    // Simulated main GPUI window is hidden (never quits).
                    closed_count += 1;
                }
                let mut out = BTreeMap::new();
                out.insert(
                    "closed_count".into(),
                    JsonValue::Integer(i64::try_from(closed_count).unwrap_or(i64::MAX)),
                );
                out.insert("hidden".into(), JsonValue::Bool(all));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::CloseCenterView => {
                let had_active_view = match self.effective_center_view() {
                    CenterStageView::Terminal => false,
                    CenterStageView::Artifact { .. } => true,
                    CenterStageView::WebViewSession { session_id, .. }
                    | CenterStageView::BuiltInWebViewSession { session_id, .. } => {
                        self.runtime.close_session(session_id)?;
                        true
                    }
                };
                self.center_view = CenterStageView::Terminal;
                let mut out = BTreeMap::new();
                out.insert("closed".into(), JsonValue::Bool(true));
                out.insert("had_active_view".into(), JsonValue::Bool(had_active_view));
                out.insert("center_view".into(), self.effective_center_view().to_json());
                Ok(JsonValue::Object(out))
            }
            ControlCommand::RegisterWasmPanel {
                id,
                path,
                title,
                open,
            } => {
                let resolved = ArtifactResolver::resolve_target(
                    &ArtifactTarget::WasmModuleDirectory(path.clone()),
                )?;
                let display_title = title.unwrap_or_else(|| id.clone());
                let kind = resolved.kind();
                if open {
                    let _ = self.record_sim_opened_artifact(
                        &resolved,
                        display_title.clone(),
                        Some(id.clone()),
                    )?;
                }
                self.wasm_panels.insert(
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
                Ok(JsonValue::Object(out))
            }
            ControlCommand::ReloadPanel { panel_id } => {
                let target_id = panel_id.unwrap_or_else(|| "artifact".into());
                if target_id == "tickets" {
                    self.sync_tickets();
                    let mut out = BTreeMap::new();
                    out.insert("reloaded".into(), JsonValue::Bool(true));
                    out.insert("panel_id".into(), JsonValue::String(target_id));
                    return Ok(JsonValue::Object(out));
                }
                let revision = if let Some(registered) = self.wasm_panels.get(&target_id).cloned() {
                    let re_resolved = ArtifactResolver::resolve_target(
                        &ArtifactTarget::WasmModuleDirectory(registered.path),
                    )?;
                    let (_url, rev) = self.record_sim_opened_artifact(
                        &re_resolved,
                        registered.title,
                        Some(target_id.clone()),
                    )?;
                    rev
                } else if target_id == "artifact" {
                    let Some(active) = self.active_artifact.as_mut() else {
                        return Err(ControlError::ExecutionFailed(
                            "no active artifact to reload".into(),
                        ));
                    };
                    if active.kind == ArtifactKind::LiveUrl {
                        active.revision = None;
                        None
                    } else {
                        // Clamp sim revision counter at u64::MAX (`PROG-072`).
                        self.artifact_revision = self.artifact_revision.saturating_add(1);
                        active.revision = Some(self.artifact_revision);
                        Some(self.artifact_revision)
                    }
                } else {
                    return Err(ControlError::ExecutionFailed(format!(
                        "unknown panel id `{target_id}`"
                    )));
                };
                let mut out = BTreeMap::new();
                out.insert("reloaded".into(), JsonValue::Bool(true));
                out.insert("panel_id".into(), JsonValue::String(target_id));
                out.insert(
                    "revision".into(),
                    match revision {
                        Some(rev) => JsonValue::Integer(i64::try_from(rev).unwrap_or(i64::MAX)),
                        None => JsonValue::Null,
                    },
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::SetLayout {
                preset,
                sidebar,
                buddies_sliver,
                tickets,
                artifact,
            } => {
                let payload = apply_layout_to_runtime(
                    &mut self.runtime,
                    preset,
                    sidebar,
                    buddies_sliver,
                    tickets,
                    artifact,
                )?;
                self.sync_sim_drawer_side_effects();
                Ok(payload)
            }
            ControlCommand::SetTheme {
                preset,
                custom_palette_id,
                overrides,
            } => {
                if let Some(custom_id) = custom_palette_id {
                    let palette = self.assets.palette(&custom_id).cloned().ok_or_else(|| {
                        ControlError::InvalidParams {
                            tool: "set_theme".into(),
                            message: format!(
                                "unknown theme preset `{custom_id}` (expected owo-brass, midnight, nord, gruvbox, catppuccin, tokyo_night, monochrome_dark, slate-light, monochrome_light, or a saved custom palette id)"
                            ),
                        }
                    })?;
                    self.custom_palette_id = Some(custom_id.clone());
                    self.theme_colors = palette
                        .colors
                        .with_attention_color(self.app_settings.attention_color)
                        .with_overrides(&overrides);
                    let mut out = BTreeMap::new();
                    out.insert("preset".into(), JsonValue::String(custom_id));
                    out.insert("is_custom".into(), JsonValue::Bool(true));
                    out.insert("colors".into(), self.theme_colors.to_json());
                    Ok(JsonValue::Object(out))
                } else {
                    if preset.is_some() {
                        self.custom_palette_id = None;
                    }
                    Ok(execute_set_theme(
                        &mut self.theme_preset,
                        &mut self.theme_colors,
                        preset,
                        &overrides,
                    ))
                }
            }
            ControlCommand::CreatePalette { palette, activate } => {
                let saved = self.assets.save_palette(palette)?;
                if activate {
                    self.custom_palette_id = Some(saved.id.clone());
                    self.theme_colors = saved
                        .colors
                        .with_attention_color(self.app_settings.attention_color);
                }
                let mut out = BTreeMap::new();
                out.insert("palette".into(), saved.to_json());
                out.insert("activated".into(), JsonValue::Bool(activate));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::ListPalettes => Ok(serialize_palettes_list_payload(
                &self.assets,
                self.theme_preset,
                self.custom_palette_id.as_deref(),
            )),
            ControlCommand::DeletePalette { id } => {
                let removed = self.assets.delete_palette(&id)?;
                let mut reset_to_builtin = false;
                if self.custom_palette_id.as_deref() == Some(id.as_str()) {
                    self.custom_palette_id = None;
                    self.theme_colors =
                        ThemeColors::resolve(self.theme_preset, self.app_settings.attention_color);
                    reset_to_builtin = true;
                }
                let mut out = BTreeMap::new();
                out.insert("deleted".into(), JsonValue::String(removed.id));
                out.insert("reset_to_builtin".into(), JsonValue::Bool(reset_to_builtin));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::CreateAmbient { spec, activate } => {
                let saved = self.assets.save_ambient(spec)?;
                if activate {
                    self.ambient.set_visible(true);
                    self.ambient.set_custom_ambient_id(Some(saved.id.clone()));
                }
                let mut out = BTreeMap::new();
                out.insert("ambient".into(), saved.to_json());
                out.insert("activated".into(), JsonValue::Bool(activate));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::ListAmbients => Ok(serialize_ambients_list_payload(
                &self.assets,
                self.ambient.preset(),
                self.ambient.custom_ambient_id(),
            )),
            ControlCommand::DeleteAmbient { id } => {
                let removed = self.assets.delete_ambient(&id)?;
                let mut reset_to_builtin = false;
                if self.ambient.custom_ambient_id() == Some(id.as_str()) {
                    self.ambient.set_custom_ambient_id(None);
                    reset_to_builtin = true;
                }
                let mut out = BTreeMap::new();
                out.insert("deleted".into(), JsonValue::String(removed.id));
                out.insert("reset_to_builtin".into(), JsonValue::Bool(reset_to_builtin));
                Ok(JsonValue::Object(out))
            }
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
                    return Err(ControlError::Core(CoreError::UnknownSession(sid)));
                }
                let saved = self
                    .assets
                    .create_buddy_sprite(&id, label, description, states)?;
                let character = saved.to_character(sim_decode_png_placeholder)?;
                self.buddies.refresh_custom_buddy(character.clone());
                if apply_to_all {
                    self.buddies.clear_all_sprite_overrides();
                    self.buddies
                        .set_active_custom_buddy(Some(character.clone()));
                } else if let Some(sid) = session_id {
                    self.buddies.set_custom_character_override(sid, character);
                }
                let mut out = BTreeMap::new();
                out.insert("buddy".into(), saved.summary_to_json());
                out.insert("applied_to_all".into(), JsonValue::Bool(apply_to_all));
                if let Some(sid) = session_id {
                    out.insert("session_id".into(), session_id_to_json(sid));
                }
                Ok(JsonValue::Object(out))
            }
            ControlCommand::ListBuddySprites => Ok(serialize_buddy_sprites_list_payload(
                &self.assets,
                self.buddies.active_custom_buddy_id(),
            )),
            ControlCommand::DeleteBuddySprite { id } => {
                let removed = self.assets.delete_buddy_sprite(&id)?;
                let cleared_active = self.buddies.clear_custom_buddy_by_id(&id);
                let mut out = BTreeMap::new();
                out.insert("deleted".into(), JsonValue::String(removed.id));
                out.insert("cleared_references".into(), JsonValue::Bool(cleared_active));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::GetKeepAliveStatus => {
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
            ControlCommand::ToggleKeepAlive => {
                let state = self.keep_alive.toggle()?;
                self.app_settings.keep_alive_enabled = state.enabled;
                if state.enabled {
                    if let Err(err) = self.keep_alive.refresh_environment() {
                        self.keep_alive_error = Some(err.to_string());
                    } else {
                        self.keep_alive_error = None;
                    }
                } else {
                    self.keep_alive_error = None;
                }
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
            ControlCommand::RequestLidSleepApproval => Ok(sim_ok_payload("state", "requested")),
            ControlCommand::SetBuddySprite { session_id, sprite } => match sprite {
                BuddySpriteCommand::CustomBuddy { id } => {
                    if self.runtime.controller().session(session_id).is_none() {
                        return Err(ControlError::Core(CoreError::UnknownSession(session_id)));
                    }
                    let character = if let Some(asset) = self.assets.buddy(&id) {
                        asset.to_character(sim_decode_png_placeholder)?
                    } else if let Some((pack_id, _)) = parse_local_pack_character_id(&id)
                        && let Some(pack_asset) = self.assets.pack(pack_id)
                        && (!pack_asset.hidden || self.app_settings.easter_egg_packs_unlocked)
                    {
                        let pack = pack_asset.to_pack(sim_decode_png_placeholder)?;
                        pack.character_by_id(&id).cloned().ok_or_else(|| {
                            ControlError::Asset(AssetError::NotFound {
                                category: crate::assets::AssetCategory::Buddy,
                                id: id.clone(),
                            })
                        })?
                    } else {
                        return Err(ControlError::Asset(AssetError::NotFound {
                            category: crate::assets::AssetCategory::Buddy,
                            id,
                        }));
                    };
                    self.buddies
                        .set_custom_character_override(session_id, character);
                    let mut out = BTreeMap::new();
                    out.insert("session_id".into(), session_id_to_json(session_id));
                    out.insert("mode".into(), JsonValue::String("custom_buddy".into()));
                    out.insert("custom_buddy_id".into(), JsonValue::String(id));
                    Ok(JsonValue::Object(out))
                }
                other => apply_buddy_sprite_command(
                    self.runtime.controller(),
                    &mut self.buddies,
                    session_id,
                    other,
                ),
            },
            ControlCommand::SetBuddyNote { session_id, note } => apply_buddy_note_command(
                self.runtime.controller(),
                &mut self.buddies,
                session_id,
                note,
            ),
            ControlCommand::ListSessions { host_id, status } => Ok(execute_list_sessions(
                self.runtime.controller(),
                &self.buddies,
                0,
                host_id.as_ref(),
                status,
            )),
            ControlCommand::GetSessionStatus { session_id } => {
                execute_get_session_status(self.runtime.controller(), &self.buddies, 0, session_id)
            }
            ControlCommand::RegisterExternalAppSession {
                title,
                bundle_id,
                app_name,
                pid,
                surface,
                window_key,
                folder,
                adopt_session_id,
            } => {
                let target =
                    ExternalAppTarget::new_with_surface(bundle_id, app_name, pid, surface, None)
                        .and_then(|target| target.with_window_key(window_key))
                        .map_err(|err| ControlError::InvalidParams {
                            tool: "register_external_app_session".into(),
                            message: err.to_string(),
                        })?;
                let (session_id, adopted) = match adopt_session_id {
                    Some(target_id) => (
                        self.runtime.adopt_external_app_session(
                            target_id,
                            title,
                            target,
                            folder.as_deref(),
                        )?,
                        true,
                    ),
                    None => (
                        self.runtime.register_external_app_session(
                            title,
                            target,
                            folder.as_deref(),
                        )?,
                        false,
                    ),
                };
                let mut out = BTreeMap::new();
                out.insert("session_id".into(), session_id_to_json(session_id));
                out.insert("adopted".into(), JsonValue::Bool(adopted));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::ReleaseExternalAppSession { session_id } => {
                let outcome = self.runtime.release_external_app_session(session_id)?;
                let mut out = BTreeMap::new();
                out.insert("session_id".into(), session_id_to_json(outcome.session_id));
                out.insert("released".into(), JsonValue::Bool(outcome.released));
                out.insert("closed".into(), JsonValue::Bool(outcome.closed));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::SetSessionStatus {
                session_id,
                status,
                subtitle,
                indicator,
            } => {
                self.runtime.set_session_status_with_options(
                    session_id,
                    status,
                    subtitle.as_deref(),
                    indicator,
                )?;
                execute_get_session_status(self.runtime.controller(), &self.buddies, 0, session_id)
            }
            ControlCommand::GetSessionStageRect { session_id } => {
                if self.runtime.controller().session(session_id).is_none() {
                    return Err(ControlError::Core(CoreError::UnknownSession(session_id)));
                }
                let selected = self.runtime.controller().active_session_id() == Some(session_id);
                let snapshot = StageRectSnapshot {
                    session_id,
                    selected,
                    mux_visible: true,
                    mux_frontmost: true,
                    native_fullscreen: false,
                    x: 240,
                    y: 28,
                    width: 960,
                    height: 720,
                };
                Ok(snapshot.to_json())
            }
            ControlCommand::ListConfiguredApps => {
                Ok(serialize_configured_apps_payload(&self.configured_apps))
            }
            ControlCommand::LaunchConfiguredApp { app_id } => {
                let Some(app) = self
                    .configured_apps
                    .iter()
                    .find(|candidate| candidate.id == app_id)
                    .cloned()
                else {
                    return Err(ControlError::ExecutionFailed(format!(
                        "configured app `{app_id}` does not exist"
                    )));
                };
                resolve_launch_invocation(&app, Some(Path::new("/Users/sim"))).map_err(|err| {
                    ControlError::InvalidParams {
                        tool: "launch_configured_app".into(),
                        message: err.to_string(),
                    }
                })?;
                if let Some(existing_id) = find_matching_session_for_configured_app(
                    self.runtime.controller().sessions(),
                    &app,
                ) {
                    self.runtime.focus_session(existing_id)?;
                    return Ok(serialize_launch_configured_app_payload(
                        &app.id,
                        existing_id,
                        false,
                        app.dock,
                    ));
                }
                let target = app.to_external_app_target(None).map_err(|err| {
                    ControlError::InvalidParams {
                        tool: "launch_configured_app".into(),
                        message: err.to_string(),
                    }
                })?;
                let session_id = self.runtime.register_external_app_session(
                    app.title.clone(),
                    target,
                    app.folder.as_deref(),
                )?;
                self.runtime.focus_session(session_id)?;
                Ok(serialize_launch_configured_app_payload(
                    &app.id, session_id, true, app.dock,
                ))
            }
            ControlCommand::ListPresets => {
                let presets: Vec<WorkspacePreset> =
                    self.workspace_presets.values().cloned().collect();
                Ok(serialize_presets_list_payload(&presets))
            }
            ControlCommand::LaunchPreset { slug } => {
                let resolved =
                    resolve_workspace_preset_sessions_in_memory(&self.workspace_presets, &slug)
                        .map_err(|err| ControlError::ExecutionFailed(err.to_string()))?;
                let plan = plan_preset_launch(
                    self.runtime.controller().folders(),
                    self.runtime.controller().sessions(),
                    &resolved,
                );
                let mut folder_id_by_name: HashMap<String, String> = self
                    .runtime
                    .controller()
                    .folders()
                    .iter()
                    .map(|folder| (folder.name.clone(), folder.id.clone()))
                    .collect();
                let mut created_folders = Vec::new();
                for folder_name in &plan.folders_to_create {
                    let folder = self.runtime.create_folder(folder_name)?;
                    folder_id_by_name.insert(folder.name.clone(), folder.id.clone());
                    created_folders.push(folder.name);
                }
                let mut created_sessions = Vec::new();
                for spec in &plan.sessions_to_spawn {
                    let host_id = HostId::new(spec.host.clone());
                    let program = spec
                        .agent
                        .as_deref()
                        .map(|agent| self.agent_registry.resolve_command(agent));
                    let session_id = self.runtime.spawn_session(
                        &host_id,
                        spec.title.clone(),
                        program,
                        Vec::new(),
                        spec.cwd.clone(),
                    )?;
                    if !spec.title.trim().is_empty() {
                        self.runtime.set_session_user_named(session_id, true)?;
                    }
                    if let Some(folder_name) = spec.folder.as_deref()
                        && let Some(folder_id) = folder_id_by_name.get(folder_name)
                    {
                        self.runtime
                            .set_session_folder(session_id, Some(folder_id))?;
                    }
                    created_sessions.push(session_id);
                }
                Ok(serialize_launch_preset_payload(
                    &slug,
                    &created_folders,
                    &created_sessions,
                    plan.skipped_sessions,
                ))
            }
            ControlCommand::SavePreset { slug, label } => {
                let preset = snapshot_workspace_preset(
                    &slug,
                    label.as_deref().unwrap_or(&slug),
                    self.runtime.controller().folders(),
                    self.runtime.controller().sessions(),
                )
                .map_err(|err| ControlError::ExecutionFailed(err.to_string()))?;
                self.workspace_presets
                    .insert(preset.slug.clone(), preset.clone());
                Ok(serialize_save_preset_payload(&preset, None))
            }
            ControlCommand::FocusSession { target, activate } => {
                let mut focused_id = match target {
                    FocusTarget::SessionId(session_id) => {
                        self.runtime.focus_session(session_id)?;
                        session_id
                    }
                    FocusTarget::Index(one_based_index) => {
                        self.runtime.focus_session_by_number(one_based_index)?
                    }
                };
                if let Some(surface_target) = self
                    .runtime
                    .controller()
                    .session(focused_id)
                    .and_then(|session| session.external_app.as_ref())
                    .and_then(|ext| ext.surface.clone())
                {
                    let (webview_id, _) = self.runtime.open_webview_session(surface_target)?;
                    focused_id = webview_id;
                }
                if activate {
                    // saturating_add - clamp sim activation telemetry counter at u64::MAX (`PROG-072`).
                    self.window_activations = self.window_activations.saturating_add(1);
                }
                let mut out = BTreeMap::new();
                out.insert("focused".into(), JsonValue::Bool(true));
                out.insert("active_session_id".into(), session_id_to_json(focused_id));
                out.insert("activated".into(), JsonValue::Bool(activate));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::CycleSession {
                direction,
                activate,
            } => {
                let focused_id = match direction {
                    CycleDirection::Next => self.runtime.focus_next_session(),
                    CycleDirection::Prev => self.runtime.focus_previous_session(),
                }
                .ok_or_else(|| ControlError::ExecutionFailed("no sessions open to cycle".into()))?;
                if activate {
                    self.record_window_activation();
                }
                Ok(serialize_cycle_result(
                    self.runtime.controller(),
                    &self.buddies,
                    0,
                    direction,
                    focused_id,
                    activate,
                ))
            }
            ControlCommand::FocusNextAttention { activate } => {
                let mut focused_id = self.runtime.focus_next_attention_session();
                if let Some(id) = focused_id
                    && let Some(surface_target) = self
                        .runtime
                        .controller()
                        .session(id)
                        .and_then(|session| session.external_app.as_ref())
                        .and_then(|ext| ext.surface.clone())
                {
                    let (webview_id, _) = self.runtime.open_webview_session(surface_target)?;
                    focused_id = Some(webview_id);
                }
                if focused_id.is_some() && activate {
                    self.record_window_activation();
                }
                Ok(serialize_attention_result(
                    self.runtime.controller(),
                    &self.buddies,
                    0,
                    focused_id,
                    activate,
                ))
            }
            ControlCommand::Activate => {
                // saturating_add - clamp sim activation telemetry counter at u64::MAX (`PROG-072`).
                self.window_activations = self.window_activations.saturating_add(1);
                let mut out = BTreeMap::new();
                out.insert("activated".into(), JsonValue::Bool(true));
                out.insert(
                    "active_session_id".into(),
                    match self.runtime.controller().active_session_id() {
                        Some(id) => session_id_to_json(id),
                        None => JsonValue::Null,
                    },
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::ListTickets { state, repository } => Ok(serialize_tickets_payload(
                self.runtime.controller().tickets(),
                state,
                repository.as_ref(),
            )),
            ControlCommand::SetTicketFilter { filter } => {
                self.ticket_filter = filter;
                Ok(serialize_tickets_state_payload(
                    &self.tickets_state_snapshot(),
                ))
            }
            ControlCommand::FocusTicket {
                ticket_id,
                activate,
            } => {
                let target_id = self.runtime.focus_ticket_session(&ticket_id)?;
                if activate {
                    self.record_window_activation();
                }
                let mut out = BTreeMap::new();
                out.insert("focused".into(), JsonValue::Bool(true));
                out.insert(
                    "ticket_id".into(),
                    JsonValue::String(ticket_id.as_str().into()),
                );
                out.insert("active_session_id".into(), session_id_to_json(target_id));
                out.insert("activated".into(), JsonValue::Bool(activate));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::OpenTicketLauncher { ticket_id } => {
                if let Some(&existing_session) = self
                    .runtime
                    .controller()
                    .linked_sessions_by_ticket()
                    .get(&ticket_id)
                {
                    return Err(ControlError::ExecutionFailed(format!(
                        "ticket {ticket_id} is already linked to active {existing_session}"
                    )));
                }
                let record = self
                    .ticket_records
                    .iter()
                    .find(|candidate| candidate.id == ticket_id && candidate.is_open)
                    .cloned()
                    .ok_or_else(|| CoreError::UnknownTicket(ticket_id.clone()))?;
                self.runtime.set_panel_visible(PanelSlot::Tickets, true)?;
                let default_host = self.default_dispatch_host_id();
                let launcher = SimDispatchLauncher::new(
                    record,
                    default_host,
                    DEFAULT_DISPATCH_AGENT.to_string(),
                    &self.agent_registry,
                );
                let snap = launcher.snapshot();
                self.dispatch_launcher = Some(launcher);
                Ok(serialize_dispatch_launcher_payload(&snap))
            }
            ControlCommand::SelectLauncherHost { host_id } => {
                if self.dispatch_launcher.is_none() {
                    return Err(ControlError::ExecutionFailed(
                        "dispatch launcher is not open".into(),
                    ));
                }
                if !self
                    .runtime
                    .controller()
                    .hosts()
                    .iter()
                    .any(|host| host.id == host_id)
                {
                    return Err(ControlError::Core(CoreError::UnknownHost(host_id)));
                }
                let Some(launcher) = self.dispatch_launcher.as_mut() else {
                    return Err(ControlError::ExecutionFailed(
                        "dispatch launcher is not open".into(),
                    ));
                };
                launcher.selected_host_id = host_id;
                launcher.recompute_preview(&self.agent_registry);
                Ok(serialize_dispatch_launcher_payload(&launcher.snapshot()))
            }
            ControlCommand::SelectLauncherAgent { agent } => {
                if !is_valid_agent_command(&agent) {
                    return Err(ControlError::InvalidParams {
                        tool: "select_launcher_agent".into(),
                        message: format!("invalid agent command `{agent}`"),
                    });
                }
                let Some(launcher) = self.dispatch_launcher.as_mut() else {
                    return Err(ControlError::ExecutionFailed(
                        "dispatch launcher is not open".into(),
                    ));
                };
                launcher.selected_agent = agent;
                launcher.recompute_preview(&self.agent_registry);
                Ok(serialize_dispatch_launcher_payload(&launcher.snapshot()))
            }
            ControlCommand::ConfirmTicketLauncher => {
                let Some(launcher) = self.dispatch_launcher.as_ref() else {
                    return Err(ControlError::ExecutionFailed(
                        "dispatch launcher is not open".into(),
                    ));
                };
                let plan = match &launcher.cached_preview {
                    Ok(plan) => plan.clone(),
                    Err(err) => return Err(ControlError::ExecutionFailed(err.clone())),
                };
                if let Some(&existing_session) = self
                    .runtime
                    .controller()
                    .linked_sessions_by_ticket()
                    .get(&plan.ticket_id)
                {
                    return Err(ControlError::ExecutionFailed(format!(
                        "ticket {} is already linked to active {existing_session}",
                        plan.ticket_id
                    )));
                }
                self.finish_sim_dispatch(plan)
            }
            ControlCommand::CancelTicketLauncher => {
                let was_open = self.dispatch_launcher.take().is_some();
                let mut out = BTreeMap::new();
                out.insert("open".into(), JsonValue::Bool(false));
                out.insert("was_open".into(), JsonValue::Bool(was_open));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::CreateSession {
                host_id,
                title,
                working_directory,
                program,
                args,
                agent_profile,
                folder_id,
                activate,
            } => {
                if let Some(ref fid) = folder_id
                    && self.runtime.controller().folder(fid).is_none()
                {
                    return Err(ControlError::Core(CoreError::UnknownFolder(fid.clone())));
                }
                let target_host = host_id
                    .unwrap_or_else(|| HostId::new(crate::host_config::DEFAULT_LOCAL_HOST_ID));
                let (resolved_program, resolved_args, canonical_profile) =
                    if let Some(ref profile_id) = agent_profile {
                        let profile =
                            self.agent_registry
                                .resolve_profile(profile_id)
                                .ok_or_else(|| ControlError::InvalidParams {
                                    tool: "create_session".into(),
                                    message: format!("unknown agent_profile `{profile_id}`"),
                                })?;
                        let mut profile_args = args;
                        profile_args = self.agent_registry.apply_skip_permissions_flag(
                            &profile.command,
                            profile_args,
                            self.app_settings.dangerously_skip_permissions,
                        );
                        (
                            Some(profile.command.clone()),
                            profile_args,
                            Some(profile.id.clone()),
                        )
                    } else {
                        let effective_args = match program.as_deref() {
                            Some(cmd) => self.agent_registry.apply_skip_permissions_flag(
                                cmd,
                                args,
                                self.app_settings.dangerously_skip_permissions,
                            ),
                            None => args,
                        };
                        (program, effective_args, None)
                    };
                let default_label = match canonical_profile.as_deref() {
                    Some(id) => format!("{id} session"),
                    None => format!("{target_host} session"),
                };
                let (session_title, has_explicit_title) = resolve_created_session_title(
                    title.as_deref(),
                    working_directory.as_deref(),
                    default_label,
                );
                let session_id = self.runtime.spawn_session(
                    &target_host,
                    session_title.clone(),
                    resolved_program,
                    resolved_args,
                    working_directory.clone(),
                )?;
                if has_explicit_title {
                    self.runtime.set_session_user_named(session_id, true)?;
                }
                if let Some(ref profile_id) = canonical_profile {
                    self.runtime
                        .set_session_agent_profile(session_id, Some(profile_id.clone()))?;
                }
                if let Some(ref fid) = folder_id {
                    self.runtime.set_session_folder(session_id, Some(fid))?;
                    self.runtime.set_folder_collapsed(fid, false)?;
                }
                if activate {
                    // saturating_add - clamp sim activation telemetry counter at u64::MAX (`PROG-072`).
                    self.window_activations = self.window_activations.saturating_add(1);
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
                out.insert(
                    "agent_profile".into(),
                    optional_str_to_json(canonical_profile.as_deref()),
                );
                out.insert(
                    "folder_id".into(),
                    optional_str_to_json(folder_id.as_deref()),
                );
                out.insert("activated".into(), JsonValue::Bool(activate));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::RenameSession { session_id, title } => {
                self.runtime.rename_session(session_id, title.clone())?;
                let mut out = BTreeMap::new();
                out.insert("session_id".into(), session_id_to_json(session_id));
                out.insert("title".into(), JsonValue::String(title));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::CloseSession { session_id } => {
                let target_id = resolve_target_session_id(
                    self.runtime.controller(),
                    session_id,
                    "no active session to close",
                )?;
                let close_result = self.runtime.close_session(target_id);
                if self.runtime.controller().session(target_id).is_none() {
                    self.buddies
                        .prune_closed_sessions(self.runtime.controller().sessions());
                    self.sync_tickets();
                }
                close_result?;
                Ok(serialize_close_result(self.runtime.controller(), target_id))
            }
            ControlCommand::DispatchTicket {
                ticket_id,
                host_id,
                agent,
            } => {
                // Reject duplicate dispatch BEFORE spawning any Session (`PROG-064`).
                if let Some(&existing_session) = self
                    .runtime
                    .controller()
                    .linked_sessions_by_ticket()
                    .get(&ticket_id)
                {
                    return Err(ControlError::ExecutionFailed(format!(
                        "ticket {ticket_id} is already linked to active {existing_session}"
                    )));
                }
                let record = self
                    .ticket_records
                    .iter()
                    .find(|candidate| candidate.id == ticket_id && candidate.is_open)
                    .cloned()
                    .ok_or_else(|| CoreError::UnknownTicket(ticket_id.clone()))?;
                let target_host = host_id.unwrap_or_else(|| self.default_dispatch_host_id());
                let target_agent = agent.unwrap_or_else(|| DEFAULT_DISPATCH_AGENT.to_string());
                let plan = plan_worktree_dispatch_with_registry(
                    &DispatchRequest {
                        ticket: record,
                        host_id: target_host,
                        repo_root: format!("/tmp/{}", ticket_id.as_str().replace(['/', '#'], "-")),
                        agent_command: target_agent,
                    },
                    &self.agent_registry,
                    false,
                )?;
                self.finish_sim_dispatch(plan)
            }
            ControlCommand::SendKeys {
                session_id,
                text,
                keys,
                enter,
                bracketed_paste,
            } => execute_send_keys(
                &mut self.runtime,
                session_id,
                text,
                &keys,
                enter,
                bracketed_paste,
            ),
            ControlCommand::ReadTerminal {
                session_id,
                scrollback_lines,
                offset,
                format,
                copy_to_clipboard,
            } => {
                let mut payload = execute_read_terminal(
                    &mut self.runtime,
                    session_id,
                    scrollback_lines,
                    offset,
                    format,
                )?;
                if copy_to_clipboard && let JsonValue::Object(ref mut map) = payload {
                    map.insert("copied".into(), JsonValue::Bool(true));
                }
                Ok(payload)
            }
            ControlCommand::CreateFolder { name, session_id } => {
                if let Some(sid) = session_id
                    && self.runtime.controller().session(sid).is_none()
                {
                    return Err(ControlError::Core(CoreError::UnknownSession(sid)));
                }
                let folder_name = name.as_deref().unwrap_or("New Folder");
                let folder = self.runtime.create_folder(folder_name)?;
                if let Some(sid) = session_id {
                    self.runtime.set_session_folder(sid, Some(&folder.id))?;
                }
                let order = self
                    .runtime
                    .controller()
                    .folders()
                    .iter()
                    .position(|f| f.id == folder.id)
                    .unwrap_or(0);
                let mut out = BTreeMap::new();
                out.insert("folder".into(), serialize_folder_payload(&folder, order));
                out.insert(
                    "session_id".into(),
                    session_id.map_or(JsonValue::Null, session_id_to_json),
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::RenameFolder { folder_id, name } => {
                self.runtime.rename_folder(&folder_id, name)?;
                let order = self
                    .runtime
                    .controller()
                    .folders()
                    .iter()
                    .position(|f| f.id == folder_id)
                    .unwrap_or(0);
                let folder = self
                    .runtime
                    .controller()
                    .folder(&folder_id)
                    .ok_or_else(|| CoreError::UnknownFolder(folder_id.clone()))?;
                let mut out = BTreeMap::new();
                out.insert("folder".into(), serialize_folder_payload(folder, order));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::SetFolderCollapsed {
                folder_id,
                collapsed,
            } => {
                let changed = self.runtime.set_folder_collapsed(&folder_id, collapsed)?;
                let order = self
                    .runtime
                    .controller()
                    .folders()
                    .iter()
                    .position(|f| f.id == folder_id)
                    .unwrap_or(0);
                let folder = self
                    .runtime
                    .controller()
                    .folder(&folder_id)
                    .ok_or_else(|| CoreError::UnknownFolder(folder_id.clone()))?;
                let mut out = BTreeMap::new();
                out.insert("folder".into(), serialize_folder_payload(folder, order));
                out.insert("changed".into(), JsonValue::Bool(changed));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::MoveSessionToFolder {
                session_id,
                folder_id,
            } => {
                let changed = self
                    .runtime
                    .set_session_folder(session_id, folder_id.as_deref())?;
                if let Some(ref fid) = folder_id {
                    let _ = self.runtime.set_folder_collapsed(fid, false);
                }
                let mut out = BTreeMap::new();
                out.insert("session_id".into(), session_id_to_json(session_id));
                out.insert(
                    "folder_id".into(),
                    optional_str_to_json(folder_id.as_deref()),
                );
                out.insert("changed".into(), JsonValue::Bool(changed));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::UngroupFolder { folder_id } => {
                self.runtime.delete_folder(&folder_id)?;
                let mut out = BTreeMap::new();
                out.insert("folder_id".into(), JsonValue::String(folder_id));
                out.insert("ungrouped".into(), JsonValue::Bool(true));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::CloseFolder { folder_id } => {
                if self.runtime.controller().folder(&folder_id).is_none() {
                    return Err(ControlError::Core(CoreError::UnknownFolder(folder_id)));
                }
                let member_ids: Vec<SessionId> = self
                    .runtime
                    .controller()
                    .sessions()
                    .iter()
                    .filter(|session| session.folder_id.as_deref() == Some(folder_id.as_str()))
                    .map(|session| session.id)
                    .collect();
                for sid in &member_ids {
                    self.runtime.close_session(*sid)?;
                }
                if self.runtime.controller().folder(&folder_id).is_some() {
                    self.runtime.delete_folder(&folder_id)?;
                }
                self.buddies
                    .prune_closed_sessions(self.runtime.controller().sessions());
                self.sync_tickets();
                let mut out = BTreeMap::new();
                out.insert("folder_id".into(), JsonValue::String(folder_id));
                out.insert(
                    "closed_session_ids".into(),
                    JsonValue::Array(member_ids.into_iter().map(session_id_to_json).collect()),
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::ReorderSidebarItems {
                session_ids,
                folder_ids,
            } => execute_reorder_sidebar_items(
                &mut self.runtime,
                session_ids.as_deref(),
                folder_ids.as_deref(),
            ),
            ControlCommand::ListAgentProfiles => Ok(serialize_agent_profiles_payload(
                &self.agent_registry,
                DEFAULT_DISPATCH_AGENT,
            )),
            ControlCommand::ListUnattachedTmuxPanes => {
                let mut out = BTreeMap::new();
                out.insert("panes".into(), JsonValue::Array(Vec::new()));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::AttachTmuxPane {
                host_id,
                tmux_pane_id,
            } => Err(ControlError::ExecutionFailed(format!(
                "no unattached tmux pane `{tmux_pane_id}` on host `{host_id}`"
            ))),
            ControlCommand::ListSessionHistory => {
                let mut out = BTreeMap::new();
                out.insert("entries".into(), JsonValue::Array(Vec::new()));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::ReopenClosedSession { .. }
            | ControlCommand::DeleteSessionHistoryEntry { .. } => {
                Err(ControlError::ExecutionFailed(
                    "no matching closed session history entry found".into(),
                ))
            }
            ControlCommand::ClearSessionHistory => {
                let mut out = BTreeMap::new();
                out.insert("cleared".into(), JsonValue::Bool(true));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::ClearAllSessions => {
                let user_ids: Vec<SessionId> = self
                    .runtime
                    .controller()
                    .sessions()
                    .iter()
                    .filter(|s| !s.is_helper)
                    .map(|s| s.id)
                    .collect();
                let closed_count = user_ids.len();
                for sid in user_ids {
                    self.runtime.close_session(sid)?;
                }
                self.buddies
                    .prune_closed_sessions(self.runtime.controller().sessions());
                self.sync_tickets();
                let mut out = BTreeMap::new();
                out.insert(
                    "closed_count".into(),
                    JsonValue::Integer(i64::try_from(closed_count).unwrap_or(i64::MAX)),
                );
                out.insert(
                    "remaining_sessions".into(),
                    JsonValue::Integer(
                        i64::try_from(self.runtime.controller().sessions().len())
                            .unwrap_or(i64::MAX),
                    ),
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::DeletePreset { slug } => {
                if self.workspace_presets.remove(&slug).is_some() {
                    let mut out = BTreeMap::new();
                    out.insert("deleted".into(), JsonValue::Bool(true));
                    out.insert("slug".into(), JsonValue::String(slug));
                    out.insert("path".into(), JsonValue::Null);
                    Ok(JsonValue::Object(out))
                } else {
                    Err(ControlError::ExecutionFailed(format!(
                        "workspace preset `{slug}` not found"
                    )))
                }
            }
            ControlCommand::RefreshAll => Ok(sim_ok_payload("refreshed", "all")),
            ControlCommand::RefreshTickets => Ok(sim_ok_payload("refreshed", "tickets")),
            ControlCommand::RefreshArtifacts => Ok(sim_ok_payload("refreshed", "artifacts")),
            ControlCommand::RefreshSystemMonitor => {
                Ok(sim_ok_payload("refreshed", "system_monitor"))
            }
            ControlCommand::ClearScrollback { role } => Ok(sim_ok_payload("role", role.as_str())),
            ControlCommand::CopyTerminalScreen {
                session_id,
                role,
                format,
            } => {
                let target_id = if let Some(sid) = session_id {
                    Some(sid)
                } else if role == TerminalRoleTarget::Helper {
                    let helper_id =
                        self.runtime
                            .controller()
                            .helper_session_id()
                            .ok_or_else(|| {
                                ControlError::ExecutionFailed(
                                    "no active helper session to copy".into(),
                                )
                            })?;
                    Some(helper_id)
                } else {
                    None
                };
                let mut payload =
                    execute_read_terminal(&mut self.runtime, target_id, None, None, format)?;
                if let JsonValue::Object(ref mut map) = payload {
                    map.insert("role".into(), JsonValue::String(role.as_str().into()));
                    map.insert("copied".into(), JsonValue::Bool(true));
                }
                Ok(payload)
            }
            ControlCommand::ShareArtifactGist { path, title } => {
                let target_path = path
                    .or_else(|| self.active_artifact.as_ref().map(|a| a.url.clone()))
                    .ok_or_else(|| {
                        ControlError::ExecutionFailed(
                            "no active artifact to share; pass `path` explicitly".into(),
                        )
                    })?;
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("path".into(), JsonValue::String(target_path));
                out.insert("title".into(), optional_str_to_json(title.as_deref()));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::OpenArtifactInBrowser { path } => {
                let target_path = path
                    .or_else(|| self.active_artifact.as_ref().map(|a| a.url.clone()))
                    .ok_or_else(|| {
                        ControlError::ExecutionFailed(
                            "no active artifact to open in browser; pass `path` explicitly".into(),
                        )
                    })?;
                Ok(sim_ok_payload("path", &target_path))
            }
            ControlCommand::ShowTerminalKeepTabs => {
                self.center_view = CenterStageView::Terminal;
                Ok(sim_ok_payload("center_view", "terminal"))
            }
            ControlCommand::OpenSampleArtifact { kind } => {
                Ok(sim_ok_payload("kind", kind.as_str()))
            }
            ControlCommand::EnsureHelperSession | ControlCommand::RestartHelperSession => {
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("session_id".into(), JsonValue::Null);
                Ok(JsonValue::Object(out))
            }
            ControlCommand::LaunchSpeak => {
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("launched".into(), JsonValue::Bool(true));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::RefreshSpeakTranscripts => Ok(sim_ok_payload("refreshed", "speak")),
            ControlCommand::SelectSpeakTab { tab } => Ok(sim_ok_payload("tab", tab.as_str())),
            ControlCommand::OpenSpeakTranscript { id } => Ok(sim_ok_payload("id", &id)),
            ControlCommand::CloseSpeakTranscript => Ok(sim_ok_payload("closed", "transcript")),
            ControlCommand::InsertSpeakTranscript { text, id } => {
                let content = text.or(id).ok_or_else(|| {
                    ControlError::ExecutionFailed(
                        "no transcript text available to insert; pass `text` or `id`".into(),
                    )
                })?;
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert(
                    "bytes".into(),
                    JsonValue::Integer(i64::try_from(content.len()).unwrap_or(i64::MAX)),
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::SelectSystemMonitorHost { host_id } => {
                if !self
                    .runtime
                    .controller()
                    .hosts()
                    .iter()
                    .any(|host| host.id == host_id)
                {
                    return Err(ControlError::Core(CoreError::UnknownHost(host_id)));
                }
                Ok(sim_ok_payload("host_id", host_id.as_str()))
            }
            ControlCommand::NudgeDailyAudit => {
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("nudged".into(), JsonValue::Bool(false));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::ListLocalBuddyPacks => {
                let active_id = self.buddies.active_local_pack_id();
                let packs: Vec<JsonValue> = self
                    .assets
                    .visible_packs(self.app_settings.easter_egg_packs_unlocked)
                    .into_iter()
                    .map(|pack| {
                        let characters: Vec<JsonValue> = pack
                            .characters
                            .iter()
                            .map(|ch| {
                                let mut ch_obj = BTreeMap::new();
                                ch_obj.insert(
                                    "id".into(),
                                    JsonValue::String(local_pack_character_id(&pack.id, &ch.id)),
                                );
                                ch_obj.insert("label".into(), JsonValue::String(ch.label.clone()));
                                JsonValue::Object(ch_obj)
                            })
                            .collect();
                        let mut obj = BTreeMap::new();
                        obj.insert("id".into(), JsonValue::String(pack.id.clone()));
                        obj.insert("label".into(), JsonValue::String(pack.label.clone()));
                        obj.insert(
                            "active".into(),
                            JsonValue::Bool(active_id == Some(pack.id.as_str())),
                        );
                        obj.insert("characters".into(), JsonValue::Array(characters));
                        JsonValue::Object(obj)
                    })
                    .collect();
                let mut out = BTreeMap::new();
                out.insert("packs".into(), JsonValue::Array(packs));
                out.insert(
                    "active_pack_id".into(),
                    active_id.map_or(JsonValue::Null, |id| JsonValue::String(id.to_string())),
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::PreviewAmbient {
                preset,
                custom_ambient_id,
            } => {
                if let Some(ref id) = custom_ambient_id
                    && self.assets.ambient(id).is_none()
                {
                    return Err(ControlError::ExecutionFailed(format!(
                        "unknown custom ambient `{id}`"
                    )));
                }
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert(
                    "preset".into(),
                    preset.map_or(JsonValue::Null, |p| JsonValue::String(p.slug().into())),
                );
                out.insert(
                    "custom_ambient_id".into(),
                    optional_str_to_json(custom_ambient_id.as_deref()),
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::ClearAmbientPreview => {
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("cleared".into(), JsonValue::Bool(true));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::NextAmbientPreset => {
                let next = self.ambient.next_preset();
                Ok(sim_ok_payload("preset", next.slug()))
            }
            ControlCommand::CyclePanelLayout => {
                Ok(serialize_layout_payload(self.runtime.controller()))
            }
            ControlCommand::ToggleDrawerSection { drawer, session_id } => {
                if self.runtime.controller().session(session_id).is_none() {
                    return Err(ControlError::Core(CoreError::UnknownSession(session_id)));
                }
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("drawer".into(), JsonValue::String(drawer.as_str().into()));
                out.insert("session_id".into(), session_id_to_json(session_id));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::DismissTicketDispatchNotice => {
                Ok(sim_ok_payload("dismissed", "ticket_dispatch_notice"))
            }
            ControlCommand::RequestOrchestrate { .. } => Err(ControlError::CapabilityDenied {
                tool: canonical_mcp_tool_name("request_orchestrate"),
                tier: CapabilityTier::Orchestrate,
                reason: "request_orchestrate must be staged via a Micro-Approval Card".into(),
            }),
            ControlCommand::GetApproval { approval_id } => Err(ControlError::ExecutionFailed(
                format!("approval card `{approval_id}` is managed by McpServer/control listener"),
            )),
            ControlCommand::BrowserNavigate { url, title } => {
                if let Some(idx) = self.sim_browser_index {
                    self.sim_browser_history.truncate(idx + 1);
                }
                self.sim_browser_history.push(url.clone());
                self.sim_browser_index = Some(self.sim_browser_history.len() - 1);
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("url".into(), JsonValue::String(url));
                if let Some(title) = title {
                    out.insert("title".into(), JsonValue::String(title));
                }
                out.insert("can_go_back".into(), JsonValue::Bool(self.sim_browser_index.is_some_and(|i| i > 0)));
                out.insert("can_go_forward".into(), JsonValue::Bool(false));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::BrowserReload => {
                let url = self
                    .sim_browser_index
                    .and_then(|i| self.sim_browser_history.get(i))
                    .cloned()
                    .ok_or_else(|| ControlError::ExecutionFailed("no active browser session".into()))?;
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("reloaded".into(), JsonValue::Bool(true));
                out.insert("url".into(), JsonValue::String(url));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::BrowserBack => {
                let idx = self
                    .sim_browser_index
                    .filter(|i| *i > 0)
                    .ok_or_else(|| ControlError::ExecutionFailed("cannot navigate back: no previous history entry".into()))?;
                let next_idx = idx - 1;
                self.sim_browser_index = Some(next_idx);
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("url".into(), JsonValue::String(self.sim_browser_history[next_idx].clone()));
                out.insert("can_go_back".into(), JsonValue::Bool(next_idx > 0));
                out.insert("can_go_forward".into(), JsonValue::Bool(true));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::BrowserForward => {
                let idx = self
                    .sim_browser_index
                    .filter(|i| *i + 1 < self.sim_browser_history.len())
                    .ok_or_else(|| ControlError::ExecutionFailed("cannot navigate forward: no next history entry".into()))?;
                let next_idx = idx + 1;
                self.sim_browser_index = Some(next_idx);
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("url".into(), JsonValue::String(self.sim_browser_history[next_idx].clone()));
                out.insert("can_go_back".into(), JsonValue::Bool(true));
                out.insert(
                    "can_go_forward".into(),
                    JsonValue::Bool(next_idx + 1 < self.sim_browser_history.len()),
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::BrowserClick { selector, x, y } => {
                if self.sim_browser_index.is_none() {
                    return Err(ControlError::ExecutionFailed("no active browser session".into()));
                }
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("clicked".into(), JsonValue::Bool(true));
                out.insert("selector".into(), optional_str_to_json(selector.as_deref()));
                if let Some(x) = x {
                    out.insert("x".into(), JsonValue::Integer(x));
                }
                if let Some(y) = y {
                    out.insert("y".into(), JsonValue::Integer(y));
                }
                Ok(JsonValue::Object(out))
            }
            ControlCommand::BrowserType { text, selector } => {
                if self.sim_browser_index.is_none() {
                    return Err(ControlError::ExecutionFailed("no active browser session".into()));
                }
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("typed_len".into(), JsonValue::Integer(text.chars().count() as i64));
                out.insert("selector".into(), optional_str_to_json(selector.as_deref()));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::BrowserKey { code, duration_ms } => {
                if self.sim_browser_index.is_none() {
                    return Err(ControlError::ExecutionFailed("no active browser session".into()));
                }
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("code".into(), JsonValue::String(code));
                out.insert("duration_ms".into(), JsonValue::Integer(duration_ms.unwrap_or(0) as i64));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::BrowserScroll {
                delta_x,
                delta_y,
                selector,
            } => {
                if self.sim_browser_index.is_none() {
                    return Err(ControlError::ExecutionFailed("no active browser session".into()));
                }
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("delta_x".into(), JsonValue::Integer(delta_x));
                out.insert("delta_y".into(), JsonValue::Integer(delta_y));
                out.insert("selector".into(), optional_str_to_json(selector.as_deref()));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::BrowserScreenshot { output } => {
                if self.sim_browser_index.is_none() {
                    return Err(ControlError::ExecutionFailed("no active browser session".into()));
                }
                let path = output.unwrap_or_else(|| "/tmp/sim-browser-screenshot.png".into());
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("path".into(), JsonValue::String(path));
                out.insert("width".into(), JsonValue::Integer(1280));
                out.insert("height".into(), JsonValue::Integer(720));
                out.insert("bytes".into(), JsonValue::Integer(64));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::BrowserDomSnapshot { max_chars } => {
                let url = self
                    .sim_browser_index
                    .and_then(|i| self.sim_browser_history.get(i))
                    .cloned()
                    .ok_or_else(|| ControlError::ExecutionFailed("no active browser session".into()))?;
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("url".into(), JsonValue::String(url));
                out.insert("title".into(), JsonValue::String("Simulated Browser".into()));
                out.insert("text".into(), JsonValue::String("Simulated DOM body".into()));
                if let Some(max_chars) = max_chars {
                    out.insert("max_chars".into(), JsonValue::Integer(max_chars as i64));
                }
                Ok(JsonValue::Object(out))
            }
            ControlCommand::BrowserConsoleLogs { level, clear } => {
                let entries: Vec<JsonValue> = self
                    .sim_browser_console_logs
                    .iter()
                    .filter(|entry| {
                        level.as_deref().is_none_or(|wanted| {
                            entry
                                .as_object()
                                .and_then(|obj| obj.get("level"))
                                .and_then(JsonValue::as_str)
                                == Some(wanted)
                        })
                    })
                    .cloned()
                    .collect();
                if clear {
                    self.sim_browser_console_logs.clear();
                }
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("count".into(), JsonValue::Integer(entries.len() as i64));
                out.insert("entries".into(), JsonValue::Array(entries));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::BrowserNetworkLog { clear } => {
                let entries = self.sim_browser_network_logs.clone();
                if clear {
                    self.sim_browser_network_logs.clear();
                }
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("count".into(), JsonValue::Integer(entries.len() as i64));
                out.insert("entries".into(), JsonValue::Array(entries));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::BrowserEvalJs { expr } => {
                if self.sim_browser_index.is_none() {
                    return Err(ControlError::ExecutionFailed("no active browser session".into()));
                }
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("value".into(), JsonValue::String(format!("sim:{expr}")));
                Ok(JsonValue::Object(out))
            }
            ControlCommand::Quit => {
                self.quit_requested = true;
                let mut out = BTreeMap::new();
                out.insert("quitting".into(), JsonValue::Bool(true));
                out.insert("accepted".into(), JsonValue::Bool(true));
                out.insert("exiting".into(), JsonValue::Bool(true));
                Ok(JsonValue::Object(out))
            }
        }
    }
}

/// Builds the simulated `{"ok": true, <key>: <value>}` acknowledgement mirroring `CockpitShell`.
#[cfg(any(test, feature = "sim"))]
fn sim_ok_payload(key: &str, value: &str) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert("ok".into(), JsonValue::Bool(true));
    out.insert(key.into(), JsonValue::String(value.into()));
    JsonValue::Object(out)
}

/// Pure-Rust simulated PNG decoder extracting validated `IHDR` dimensions for `SimControlServer` (`PROG-039`, `PROG-045`).
#[cfg(any(test, feature = "sim"))]
fn sim_decode_png_placeholder(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if bytes.len() < 24 {
        return Err("truncated PNG bytes".into());
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    let len = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| "PNG dimension overflow".to_string())?;
    Ok((width, height, vec![255u8; len]))
}

#[cfg(test)]
mod component_manifest_tests {
    use super::{CANONICAL_DIRECT_SOCKET_DISPLAY, DEFAULT_CONTROL_SOCKET_RELATIVE_PATH};
    use crate::json::parse_json;

    #[test]
    fn packaging_component_manifest_matches_canonical_socket_and_schema() -> Result<(), String> {
        let raw = include_str!("../../../packaging/owo-component.json");
        let parsed = parse_json(raw).map_err(|err| format!("invalid manifest JSON: {err}"))?;
        let obj = parsed
            .as_object()
            .ok_or_else(|| "manifest root must be a JSON object".to_string())?;

        assert_eq!(obj.get("schema_version").and_then(|v| v.as_u64()), Some(1));
        assert_eq!(obj.get("service_id").and_then(|v| v.as_str()), Some("mux"));
        assert_eq!(
            obj.get("binary_path").and_then(|v| v.as_str()),
            Some("Contents/MacOS/owo-mux")
        );

        let expected_socket = format!("~/{DEFAULT_CONTROL_SOCKET_RELATIVE_PATH}");
        assert_eq!(expected_socket, CANONICAL_DIRECT_SOCKET_DISPLAY);
        assert_eq!(
            obj.get("direct_socket").and_then(|v| v.as_str()),
            Some(expected_socket.as_str())
        );
        assert_eq!(
            obj.get("config_file").and_then(|v| v.as_str()),
            Some("mux.toml")
        );
        assert_eq!(
            obj.get("config_schema_path").and_then(|v| v.as_str()),
            Some("mux.schema.json")
        );
        assert_eq!(
            obj.get("default_policy_tier").and_then(|v| v.as_str()),
            Some("allow")
        );

        let ui_surface = obj
            .get("ui_surface")
            .and_then(|v| v.as_object())
            .ok_or_else(|| "ui_surface must be an object".to_string())?;
        assert_eq!(
            ui_surface.get("surface").and_then(|v| v.as_str()),
            Some("mux")
        );

        let purge = obj
            .get("purge_metadata")
            .and_then(|v| v.as_object())
            .ok_or_else(|| "purge_metadata must be an object".to_string())?;
        assert_eq!(
            purge.get("runtime_dir").and_then(|v| v.as_str()),
            Some("mux")
        );
        assert_eq!(
            purge.get("bundle_id").and_then(|v| v.as_str()),
            Some("dev.constdecimalserrno.owo-mux")
        );
        Ok(())
    }
}
