use std::collections::BTreeMap;
use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(any(test, feature = "sim"))]
use crate::artifacts::ArtifactResolver;
use crate::artifacts::{ArtifactError, ArtifactKind};
use crate::buddies::{
    BuddyError, BuddyStateController, BuddyViewState, CustomSpriteGrid, MAX_CUSTOM_NOTE_CHARS,
    parse_species_name,
};
use crate::controller::CockpitController;
#[cfg(any(test, feature = "sim"))]
use crate::domain::{ArtifactTarget, Host};
use crate::domain::{
    HostId, Panel, PanelSlot, Session, SessionId, SessionStatus, Ticket, TicketId, TicketState,
};
use crate::error::CoreError;
use crate::host_config::{CodeBuddyConfig, parse_toml_string, strip_toml_comment};
use crate::input::{KeyModifiers, TerminalKeyInput, encode_key_input, encode_paste_bytes};
use crate::json::{JsonValue, decode_base64, parse_json};
use crate::runtime::CockpitRuntime;
use crate::session_backend::SessionBackend;
#[cfg(any(test, feature = "sim"))]
use crate::session_backend::SimSessionBackend;
use crate::terminal::TerminalBackend;
#[cfg(any(test, feature = "sim"))]
use crate::terminal::{SimTerminalBackend, TerminalSize};
use crate::theme::{ThemeColors, ThemeOverrides, ThemePreset};
use crate::tickets::RepoSlug;
#[cfg(any(test, feature = "sim"))]
use crate::tickets::{
    DEFAULT_DISPATCH_AGENT, DEFAULT_DISPATCH_HOST, DispatchRequest, TicketFilter, TicketRecord,
    group_tickets, plan_worktree_dispatch,
};

/// Supported MCP JSON-RPC protocol revision advertised during `initialize`.
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
/// Canonical MCP server name advertised in `initialize.result.serverInfo.name`.
pub const MCP_SERVER_NAME: &str = "code-buddy";
/// Relative path under `$HOME` for the user-only `0o600` macOS control Unix domain socket.
pub const DEFAULT_CONTROL_SOCKET_RELATIVE_PATH: &str =
    "Library/Application Support/code-buddy/control.sock";
/// Maximum byte length of a Unix socket path that fits macOS's 104-byte `sockaddr_un.sun_path` with NUL terminator.
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 103;
/// Maximum byte length of a single newline-delimited JSON-RPC control or MCP message (1 MiB).
pub const MAX_CONTROL_MESSAGE_BYTES: usize = 1_048_576;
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
    /// Another live Code Buddy instance is already listening on the target control socket.
    AlreadyListening { path: PathBuf },
    /// Control socket path pointed to an unsafe file type (symlink or non-socket) or failed mode verification.
    UnsafeSocketPath { path: PathBuf, reason: String },
    /// Running Code Buddy desktop app was not reachable on `control.sock`.
    ServerUnavailable { path: PathBuf, message: String },
    /// A control command failed during execution against the live cockpit state.
    ExecutionFailed(String),
    /// Wrapped core domain error.
    Core(CoreError),
    /// Wrapped Artifact validation error.
    Artifact(ArtifactError),
    /// Wrapped Buddy validation error.
    Buddy(BuddyError),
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
            Self::UnknownTool(_) | Self::InvalidParams { .. } => JSONRPC_INVALID_PARAMS,
            Self::CapabilityDenied { .. } => JSONRPC_CAPABILITY_DENIED,
            Self::ExecutionFailed(_)
            | Self::Core(_)
            | Self::Artifact(_)
            | Self::Buddy(_)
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
                    "another live Code Buddy instance is already listening on {}",
                    path.display()
                )
            }
            Self::UnsafeSocketPath { path, reason } => {
                write!(f, "unsafe control socket path {}: {reason}", path.display())
            }
            Self::ServerUnavailable { path, message } => {
                write!(
                    f,
                    "Code Buddy control socket {} is unavailable ({message}); launch Code Buddy first",
                    path.display()
                )
            }
            Self::ExecutionFailed(msg) => write!(f, "{msg}"),
            Self::Core(err) => write!(f, "{err}"),
            Self::Artifact(err) => write!(f, "{err}"),
            Self::Buddy(err) => write!(f, "{err}"),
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

/// Capability tier governing each Code Buddy MCP tool per `ADR-0004`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CapabilityTier {
    /// Read-only inspection and non-mutating focus/window navigation (`focus_session`, `cycle_session`, `focus_next_attention`, `activate`, enabled by default).
    Read,
    /// Visual customization: Panels, Artifacts, Rust -> WASM Panels, themes, and Buddies (enabled by default).
    Customize,
    /// High-privilege cross-session orchestration: `create_session`, `close_session`, `dispatch_ticket`, `send_keys`, `read_terminal`, `quit` (fail-closed by default in MCP).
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
/// `activate`, `focus_session`, `cycle_session`, and `focus_next_attention` belong to
/// `CapabilityTier::Read` because navigating focus does not mutate sessions or send input.
/// `close_session`, `read_terminal`, and `quit` belong to `CapabilityTier::Orchestrate` so
/// `code-buddy mcp` stays fail-closed against cross-session exfiltration or destructive actions (`ADR-0004`).
pub fn tool_tier_by_name(tool_name: &str) -> Option<CapabilityTier> {
    match tool_name {
        "list_panels"
        | "list_sessions"
        | "get_session_status"
        | "focus_session"
        | "cycle_session"
        | "focus_next_attention"
        | "activate"
        | "list_tickets" => Some(CapabilityTier::Read),
        "open_artifact"
        | "register_wasm_panel"
        | "reload_panel"
        | "set_layout"
        | "set_theme"
        | "set_buddy_species"
        | "set_buddy_sprite"
        | "set_buddy_note" => Some(CapabilityTier::Customize),
        "create_session" | "close_session" | "dispatch_ticket" | "send_keys" | "read_terminal"
        | "quit" => Some(CapabilityTier::Orchestrate),
        _ => None,
    }
}

/// Fail-closed capability policy controlling whether high-privilege `orchestrate` tools are permitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct McpPolicy {
    /// Whether high-privilege `orchestrate` MCP tools (`create_session`, `close_session`, `dispatch_ticket`, `send_keys`, `read_terminal`, `quit`) are enabled (defaults to `false`).
    pub allow_orchestrate: bool,
}

impl McpPolicy {
    /// Constructs an explicit `McpPolicy` with `allow_orchestrate` set to `enabled`.
    pub const fn with_orchestrate(enabled: bool) -> Self {
        Self {
            allow_orchestrate: enabled,
        }
    }

    /// Returns `true` when `tier` is permitted under this policy.
    pub const fn allows(&self, tier: CapabilityTier) -> bool {
        match tier {
            CapabilityTier::Read | CapabilityTier::Customize => true,
            CapabilityTier::Orchestrate => self.allow_orchestrate,
        }
    }

    /// Authorizes a known tool name fail-closed before argument parsing runs (`PROG-064`).
    pub fn authorize_tool_name(&self, tool_name: &str) -> Result<(), ControlError> {
        let Some(tier) = tool_tier_by_name(tool_name) else {
            return Err(ControlError::UnknownTool(tool_name.to_string()));
        };
        if self.allows(tier) {
            return Ok(());
        }
        Err(ControlError::CapabilityDenied {
            tool: tool_name.to_string(),
            tier,
            reason: "orchestrate tier is disabled by default; opt in via `--allow-orchestrate` or `[mcp] allow_orchestrate = true` in `~/.config/code-buddy/config.toml`".into(),
        })
    }
}

/// Parsed `[mcp]` configuration loaded from `~/.config/code-buddy/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct McpConfig {
    /// Explicitly opts into `orchestrate` MCP tools (`create_session`, `close_session`, `dispatch_ticket`, `send_keys`, `read_terminal`, `quit`). Defaults to `false`.
    pub allow_orchestrate: bool,
    /// Optional override for the control Unix domain socket path.
    pub socket_path: Option<PathBuf>,
}

impl McpConfig {
    /// Resolves the canonical config path via `CodeBuddyConfig::default_path()` (`RULE-027`).
    pub fn default_config_path() -> Option<PathBuf> {
        CodeBuddyConfig::default_path()
    }

    /// Loads `[mcp]` config from the default path, returning fail-closed defaults when missing (`PROG-074`).
    pub fn load_default() -> Result<Self, CoreError> {
        match Self::default_config_path() {
            Some(path) => Self::load_from_path(&path),
            None => Ok(Self::default()),
        }
    }

    /// Loads and validates `[mcp]` config from `path`, treating missing files as fail-closed defaults (`PROG-074`).
    pub fn load_from_path(path: &Path) -> Result<Self, CoreError> {
        let content = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => {
                return Err(CoreError::InvalidConfig {
                    key: path.display().to_string(),
                    message: format!("failed to read config: {err}"),
                });
            }
        };
        parse_mcp_config(&content)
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

/// Parses and strictly validates the `[mcp]` table from `~/.config/code-buddy/config.toml` (`PROG-075`).
///
/// Sibling tables (`[hosts]`, `[tickets]`, `[dispatch]`, `[repos]`) are skipped cleanly so all Code Buddy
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
                config.allow_orchestrate = match value {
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
                };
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
    /// Inline Buddies enabled; Sidebar, Tickets, and Artifact hidden for full-width Terminal focus.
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
            Self::Focus => (false, true, false, false),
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
    /// Switches the Session's Buddy to a built-in species sprite.
    Species(crate::domain::BuddySpecies),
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

/// Strongly-typed control command covering all 22 Code Buddy control/MCP tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlCommand {
    /// Lists all 5 built-in Panel slots and any registered WASM Panels with visibility metadata.
    ListPanels,
    /// Opens a URL or local HTML/WASM artifact inside the right-drawer Artifacts tab.
    OpenArtifact {
        /// HTTP(S) URL or local filesystem path to load.
        target: String,
        /// Optional display title overriding the derived artifact label.
        title: Option<String>,
    },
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
    /// Switches the active color theme preset and/or applies hex color token overrides.
    SetTheme {
        /// Optional built-in theme preset applied before token overrides.
        preset: Option<ThemePreset>,
        /// Optional per-token hex color overrides layered onto the resolved theme.
        overrides: ThemeOverrides,
    },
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
    /// Focuses a Session by stable ID or 1-based Sidebar index, optionally foregrounding the app window.
    FocusSession {
        /// Session selector (`SessionId` or 1-based Sidebar `Index`).
        target: FocusTarget,
        /// Whether to bring the macOS Code Buddy window to the foreground (defaults to `true`).
        activate: bool,
    },
    /// Cycles focus forward or backward in deterministic Sidebar order with wraparound.
    CycleSession {
        /// Wraparound direction (`Next` or `Prev`) in Sidebar order.
        direction: CycleDirection,
        /// Whether to bring the macOS Code Buddy window to the foreground (defaults to `true`).
        activate: bool,
    },
    /// Jumps focus to the next `NeedsAttention` Session, returning `focused: false` when none need attention.
    FocusNextAttention {
        /// Whether to bring the macOS Code Buddy window to the foreground (defaults to `true`).
        activate: bool,
    },
    /// Raises the macOS Code Buddy window to the foreground and focuses the active terminal pane.
    Activate,
    /// Lists cached Tickets, optionally filtered by state (`open`/`closed`) and/or repository slug.
    ListTickets {
        /// Optional Ticket state filter.
        state: Option<TicketState>,
        /// Optional `owner/repo` filter.
        repository: Option<RepoSlug>,
    },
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
        /// Whether to bring the macOS Code Buddy window to the foreground (defaults to `true`).
        activate: bool,
    },
    /// Closes the specified Session (or the currently active Session when `session_id` is `None`).
    CloseSession {
        /// Target Session ID to close, or `None` to close the currently active Session.
        session_id: Option<SessionId>,
    },
    /// Dispatches an open Ticket into a fresh git worktree Session on the chosen Host.
    DispatchTicket {
        /// Target Ticket ID (`owner/repo#number`) to dispatch.
        ticket_id: TicketId,
        /// Optional target Host ID; `None` uses the Ticket's default Host.
        host_id: Option<HostId>,
        /// Optional coding-agent CLI name (`agy`, `claude`, `codex`) to launch in the worktree.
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
    /// Reads the visible viewport text and terminal grid dimensions for a target or active Session.
    ReadTerminal {
        /// Target Session ID, or `None` to read the currently active Session's visible viewport.
        session_id: Option<SessionId>,
    },
    /// Cleanly quits the running Code Buddy desktop application and unlinks `control.sock`.
    Quit,
}

impl ControlCommand {
    /// Returns the capability tier required to execute this command.
    pub const fn tier(&self) -> CapabilityTier {
        match self {
            Self::ListPanels
            | Self::ListSessions { .. }
            | Self::GetSessionStatus { .. }
            | Self::FocusSession { .. }
            | Self::CycleSession { .. }
            | Self::FocusNextAttention { .. }
            | Self::Activate
            | Self::ListTickets { .. } => CapabilityTier::Read,
            Self::OpenArtifact { .. }
            | Self::RegisterWasmPanel { .. }
            | Self::ReloadPanel { .. }
            | Self::SetLayout { .. }
            | Self::SetTheme { .. }
            | Self::SetBuddySprite { .. }
            | Self::SetBuddyNote { .. } => CapabilityTier::Customize,
            Self::CreateSession { .. }
            | Self::CloseSession { .. }
            | Self::DispatchTicket { .. }
            | Self::SendKeys { .. }
            | Self::ReadTerminal { .. }
            | Self::Quit => CapabilityTier::Orchestrate,
        }
    }

    /// Returns the canonical MCP tool name for this command.
    pub const fn tool_name(&self) -> &'static str {
        match self {
            Self::ListPanels => "list_panels",
            Self::OpenArtifact { .. } => "open_artifact",
            Self::RegisterWasmPanel { .. } => "register_wasm_panel",
            Self::ReloadPanel { .. } => "reload_panel",
            Self::SetLayout { .. } => "set_layout",
            Self::SetTheme { .. } => "set_theme",
            Self::SetBuddySprite { .. } => "set_buddy_sprite",
            Self::SetBuddyNote { .. } => "set_buddy_note",
            Self::ListSessions { .. } => "list_sessions",
            Self::GetSessionStatus { .. } => "get_session_status",
            Self::FocusSession { .. } => "focus_session",
            Self::CycleSession { .. } => "cycle_session",
            Self::FocusNextAttention { .. } => "focus_next_attention",
            Self::Activate => "activate",
            Self::ListTickets { .. } => "list_tickets",
            Self::CreateSession { .. } => "create_session",
            Self::CloseSession { .. } => "close_session",
            Self::DispatchTicket { .. } => "dispatch_ticket",
            Self::SendKeys { .. } => "send_keys",
            Self::ReadTerminal { .. } => "read_terminal",
            Self::Quit => "quit",
        }
    }

    /// Validates an MCP tool name and JSON arguments into a typed `ControlCommand` (`PROG-064`).
    pub fn from_tool_call(name: &str, arguments: &JsonValue) -> Result<Self, ControlError> {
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

        match name {
            "list_panels" => {
                reject_unknown_keys(name, args, &[])?;
                Ok(Self::ListPanels)
            }
            "open_artifact" => {
                reject_unknown_keys(name, args, &["target", "title"])?;
                let target = require_non_empty_string(name, args, "target")?;
                let title = optional_non_empty_string(name, args, "title")?;
                Ok(Self::OpenArtifact { target, title })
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
                let preset = optional_non_empty_string(name, args, "preset")?
                    .map(|raw| ThemePreset::parse(&raw))
                    .transpose()?;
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
                if preset.is_none() && overrides.is_empty() {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message: "specify at least one of preset or overrides".into(),
                    });
                }
                Ok(Self::SetTheme { preset, overrides })
            }
            "set_buddy_species" => {
                reject_unknown_keys(name, args, &["session_id", "species"])?;
                let session_id = require_session_id(name, args)?;
                let species = require_buddy_species(name, args)?;
                Ok(Self::SetBuddySprite {
                    session_id,
                    sprite: BuddySpriteCommand::Species(species),
                })
            }
            "set_buddy_sprite" => {
                reject_unknown_keys(
                    name,
                    args,
                    &["session_id", "species", "custom_rgba", "clear"],
                )?;
                let session_id = require_session_id(name, args)?;
                let has_species =
                    matches!(args.get("species"), Some(v) if !matches!(v, JsonValue::Null));
                let has_custom =
                    matches!(args.get("custom_rgba"), Some(v) if !matches!(v, JsonValue::Null));
                let clear = optional_bool(name, args, "clear")?.unwrap_or(false);
                let chosen =
                    usize::from(has_species) + usize::from(has_custom) + usize::from(clear);
                if chosen != 1 {
                    return Err(ControlError::InvalidParams {
                        tool: name.into(),
                        message:
                            "specify exactly one of `species`, `custom_rgba`, or `clear: true`"
                                .into(),
                    });
                }
                let sprite = if clear {
                    BuddySpriteCommand::Clear
                } else if has_species {
                    BuddySpriteCommand::Species(require_buddy_species(name, args)?)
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
                    // Validate dimensions and exact RGBA byte count before execution (`PROG-064`).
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
                        "activate",
                    ],
                )?;
                let host_id = optional_non_empty_string(name, args, "host_id")?.map(HostId::new);
                let title = optional_non_empty_string(name, args, "title")?;
                let working_directory = optional_non_empty_string(name, args, "working_directory")?;
                let program = optional_non_empty_string(name, args, "program")?;
                let cmd_args = optional_string_array(name, args, "args")?;
                let activate = optional_bool(name, args, "activate")?.unwrap_or(true);
                Ok(Self::CreateSession {
                    host_id,
                    title,
                    working_directory,
                    program,
                    args: cmd_args,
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
                reject_unknown_keys(name, args, &["session_id"])?;
                let session_id = optional_session_id(name, args)?;
                Ok(Self::ReadTerminal { session_id })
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
            Self::ListPanels => {}
            Self::OpenArtifact { target, title } => {
                map.insert("target".into(), JsonValue::String(target.clone()));
                if let Some(title) = title {
                    map.insert("title".into(), JsonValue::String(title.clone()));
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
            Self::SetTheme { preset, overrides } => {
                if let Some(preset) = preset {
                    map.insert("preset".into(), JsonValue::String(preset.as_str().into()));
                }
                if !overrides.is_empty() {
                    map.insert(
                        "overrides".into(),
                        JsonValue::Object(overrides.to_json_object()),
                    );
                }
            }
            Self::SetBuddySprite { session_id, sprite } => {
                map.insert("session_id".into(), session_id_to_json(*session_id));
                match sprite {
                    BuddySpriteCommand::Species(species) => {
                        map.insert("species".into(), JsonValue::String(species.slug().into()));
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
            Self::ReadTerminal { session_id } => {
                if let Some(session_id) = session_id {
                    map.insert("session_id".into(), session_id_to_json(*session_id));
                }
            }
            Self::Quit => {}
        }
        JsonValue::Object(map)
    }
}

/// Validates that a custom WASM Panel `id` does not shadow a built-in Panel and uses 1..=64 ASCII `[A-Za-z0-9_-]` chars.
fn validate_wasm_panel_id(id: &str) -> Result<(), ControlError> {
    let lower = id.to_ascii_lowercase();
    if RESERVED_PANEL_IDS.contains(&lower.as_str()) {
        return Err(ControlError::InvalidParams {
            tool: "register_wasm_panel".into(),
            message: format!("`id` `{id}` is reserved for a built-in Panel"),
        });
    }
    if id.len() > MAX_WASM_PANEL_ID_LEN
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

/// Parses a `list_tickets` state filter string (`frontier`, `active`, `blocked`, or `closed`).
fn parse_ticket_state(raw: &str) -> Result<TicketState, ControlError> {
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
pub fn apply_layout_to_runtime<S: SessionBackend, T: TerminalBackend>(
    runtime: &mut CockpitRuntime<S, T>,
    preset: Option<LayoutPreset>,
    sidebar: Option<bool>,
    buddies_sliver: Option<bool>,
    tickets: Option<bool>,
    artifact: Option<bool>,
) -> Result<JsonValue, ControlError> {
    if let Some(layout_preset) = preset {
        let (preset_sidebar, preset_buddies, preset_tickets, preset_artifact) =
            layout_preset.panel_visibility();
        runtime.set_panel_visible(PanelSlot::Sidebar, preset_sidebar)?;
        runtime.set_panel_visible(PanelSlot::BuddiesSliver, preset_buddies)?;
        runtime.set_panel_visible(PanelSlot::Tickets, preset_tickets)?;
        runtime.set_panel_visible(PanelSlot::Artifact, preset_artifact)?;
    }
    if let Some(visible) = sidebar {
        runtime.set_panel_visible(PanelSlot::Sidebar, visible)?;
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

    let controller = runtime.controller();
    let mut out = BTreeMap::new();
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
    Ok(JsonValue::Object(out))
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
            serialize_session_payload(session, active_id, buddy_view)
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
    Ok(serialize_session_payload(
        session,
        controller.active_session_id(),
        buddy_view,
    ))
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

/// Shared `read_terminal` executor used by both `CockpitShell` and `SimControlServer` (`RULE-027`).
pub fn execute_read_terminal<S: SessionBackend, T: TerminalBackend>(
    runtime: &mut CockpitRuntime<S, T>,
    session_id: Option<SessionId>,
) -> Result<JsonValue, ControlError> {
    let target_id = resolve_target_session_id(
        runtime.controller(),
        session_id,
        "no active session to read",
    )?;
    let text = runtime.session_visible_text(target_id)?;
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
        "unread_attention".into(),
        JsonValue::Bool(session.unread_attention),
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
    if let Some(view) = buddy_view {
        obj.insert(
            "buddy_species".into(),
            JsonValue::String(view.species.slug().into()),
        );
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
    }
    JsonValue::Object(obj)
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
        .map(|ticket| {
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
        })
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

/// Port trait implemented by the live Code Buddy desktop shell (`UnixControlClient` over `control.sock`)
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

/// Authorizes a `tools/call` tool name against `policy` before parsing its `arguments` into a `ControlCommand`.
fn parse_and_authorize_tool_call(
    params: &JsonValue,
    policy: McpPolicy,
) -> Result<ControlCommand, ControlError> {
    let (tool_name, arguments) = extract_call_params("tools/call", params)?;
    // Enforce fail-closed capability gate BEFORE validating arguments (`PROG-064`).
    policy.authorize_tool_name(tool_name)?;
    ControlCommand::from_tool_call(tool_name, &arguments)
}

/// Returns `true` for the session/terminal commands exposed on the native `code-buddy ctl` (`ctl/call`) channel.
fn is_ctl_tool_name(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "activate"
            | "quit"
            | "list_sessions"
            | "focus_session"
            | "cycle_session"
            | "focus_next_attention"
            | "create_session"
            | "close_session"
            | "send_keys"
            | "read_terminal"
    )
}

/// Validates a native `ctl/call` request arriving over the user-only `0o600` control socket.
///
/// Restricts `ctl/call` to the explicit `code-buddy ctl` command allowlist and enforces full
/// `ControlCommand::from_tool_call` schema validation (`PROG-064`), while keeping MCP `tools/call`
/// strictly fail-closed under `McpPolicy`.
fn parse_ctl_call(params: &JsonValue) -> Result<ControlCommand, ControlError> {
    let (tool_name, arguments) = extract_call_params("ctl/call", params)?;
    if !is_ctl_tool_name(tool_name) {
        return Err(ControlError::UnknownTool(tool_name.to_string()));
    }
    ControlCommand::from_tool_call(tool_name, &arguments)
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

/// Pure-Rust MCP JSON-RPC 2.0 protocol handler enforcing the two-tier capability boundary.
pub struct McpServer<S: ControlServer> {
    /// Fail-closed capability policy governing which MCP tools are advertised and authorized.
    policy: McpPolicy,
    /// Underlying `ControlServer` adapter executing validated `ControlCommand`s.
    backend: S,
}

impl<S: ControlServer> McpServer<S> {
    /// Creates an MCP protocol handler gated by `policy` over `backend`.
    pub const fn new(policy: McpPolicy, backend: S) -> Self {
        Self { policy, backend }
    }

    /// Returns a read-only reference to the underlying `ControlServer`.
    pub const fn backend(&self) -> &S {
        &self.backend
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
                let command = match parse_and_authorize_tool_call(&envelope.params, self.policy) {
                    Ok(cmd) => cmd,
                    Err(err) => {
                        return Some(jsonrpc_error_line(
                            response_id,
                            err.jsonrpc_code(),
                            &err.to_string(),
                        ));
                    }
                };
                match self.backend.execute(command) {
                    Ok(payload) => Some(jsonrpc_result_line(
                        response_id,
                        wrap_mcp_tool_success(payload),
                    )),
                    Err(err @ ControlError::CapabilityDenied { .. }) => Some(jsonrpc_error_line(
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
            other => Some(jsonrpc_error_line(
                response_id,
                JSONRPC_METHOD_NOT_FOUND,
                &format!("unknown JSON-RPC method `{other}`"),
            )),
        }
    }
}

/// Closed set of health probe states returned by `control.sock` `"health"` and `code-buddy health` (`PROG-013`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HealthStatus {
    /// Desktop app is running and the GPUI UI heartbeat is within threshold.
    Ok,
    /// Desktop app socket is bound, but the GPUI UI heartbeat exceeded the stall threshold or timed out.
    UiStalled,
    /// No live Code Buddy desktop instance is listening on the target control socket.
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

/// Structured, read-only health snapshot returned over `control.sock` and printed by `code-buddy health` (`PROG-012`, `PROG-013`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthReport {
    /// Closed health state (`ok`, `ui_stalled`, `not_running`, `disabled`, or `error`).
    pub status: HealthStatus,
    /// Running desktop app PID when reported by a live listener.
    pub pid: Option<u32>,
    /// Resolved control Unix domain socket path probed.
    pub socket_path: String,
    /// Milliseconds elapsed since the last GPUI `poll_task` heartbeat when known.
    pub heartbeat_age_ms: Option<u64>,
    /// Whether the live control socket has `orchestrate` tools enabled.
    pub allow_orchestrate: Option<bool>,
    /// Code Buddy crate version string.
    pub version: String,
    /// Optional human-readable diagnostic detail for non-`ok` states.
    pub detail: Option<String>,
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
            detail: Some(detail),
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
        if let Some(detail) = &self.detail {
            obj.insert("detail".into(), JsonValue::String(detail.clone()));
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
        Ok(Self {
            status,
            pid,
            socket_path,
            heartbeat_age_ms,
            allow_orchestrate,
            version,
            detail,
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

/// Lock-free GPUI main-thread heartbeat tracker shared between `CockpitShell::poll_task` and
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
}

impl UiHeartbeat {
    /// Constructs a `UiHeartbeat` with an explicit initial beat and stall threshold in milliseconds.
    pub const fn new(initial_epoch_ms: Option<u64>, stall_threshold_ms: u64) -> Self {
        match initial_epoch_ms {
            Some(ms) => Self {
                has_beat: AtomicBool::new(true),
                last_beat_epoch_ms: AtomicU64::new(ms),
                stall_threshold_ms,
            },
            None => Self {
                has_beat: AtomicBool::new(false),
                last_beat_epoch_ms: AtomicU64::new(0),
                stall_threshold_ms,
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
            detail: None,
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
/// delegating `"health"` to the non-blocking `health` callback without touching `dispatch`.
///
/// `"tools/call"` shares `parse_and_authorize_tool_call` with `McpServer` (`RULE-027`) so MCP
/// callers (`code-buddy mcp`) remain strictly fail-closed under `policy`. `"ctl/call"` validates
/// and dispatches the local `code-buddy ctl` CLI allowlist over the user-only `0o600` socket.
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
    handle_control_socket_line_inner(line, policy, Some(&mut health), &mut dispatch)
}

/// Handles one JSON-RPC 2.0 `tools/call` or `ctl/call` request arriving directly on the `0o600`
/// Unix control socket without a health provider (replies `-32601` to `"health"`).
pub fn handle_control_socket_line<F>(line: &str, policy: McpPolicy, mut dispatch: F) -> String
where
    F: FnMut(ControlCommand) -> Result<JsonValue, ControlError>,
{
    handle_control_socket_line_inner(line, policy, None, &mut dispatch)
}

/// Dispatches one JSON-RPC 2.0 `control.sock` request line (`ping`, `health`, `tools/call`, or `ctl/call`),
/// enforcing `policy` on `tools/call` and returning a serialized JSON-RPC 2.0 response line.
fn handle_control_socket_line_inner(
    line: &str,
    policy: McpPolicy,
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

    match envelope.method.as_str() {
        "ping" => jsonrpc_result_line(response_id, JsonValue::Object(BTreeMap::new())),
        "health" => match health {
            Some(provider) => jsonrpc_result_line(response_id, provider()),
            None => jsonrpc_error_line(
                response_id,
                JSONRPC_METHOD_NOT_FOUND,
                "unsupported control socket method `health`",
            ),
        },
        "tools/call" | "ctl/call" => {
            let parsed = if envelope.method == "tools/call" {
                parse_and_authorize_tool_call(&envelope.params, policy)
            } else {
                parse_ctl_call(&envelope.params)
            };
            let command = match parsed {
                Ok(cmd) => cmd,
                Err(err) => {
                    return jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string());
                }
            };
            match dispatch(command) {
                Ok(payload) => jsonrpc_result_line(response_id, payload),
                Err(err) => jsonrpc_error_line(response_id, err.jsonrpc_code(), &err.to_string()),
            }
        }
        other => jsonrpc_error_line(
            response_id,
            JSONRPC_METHOD_NOT_FOUND,
            &format!("unsupported control socket method `{other}`"),
        ),
    }
}

/// Builds a compact JSON-RPC 2.0 `"health"` request line for `code-buddy health`.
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
        /// Numeric JSON-RPC or Code Buddy error code.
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

/// Builds a compact JSON-RPC 2.0 `ctl/call` request line for `code-buddy ctl` over `control.sock`.
pub fn encode_control_ctl_request(id: i64, command: &ControlCommand) -> String {
    encode_control_method_request("ctl/call", id, command)
}

/// Encodes a JSON-RPC 2.0 call request line targeting `method` with `command`'s wire parameters (`RULE-027`).
fn encode_control_method_request(method: &str, id: i64, command: &ControlCommand) -> String {
    let mut params = BTreeMap::new();
    params.insert("name".into(), JsonValue::String(command.tool_name().into()));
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

/// Builds the MCP `tools/list` catalog, omitting `orchestrate` tools unless `policy.allow_orchestrate()` is enabled.
fn build_tools_list_result(policy: McpPolicy) -> JsonValue {
    let mut tools = vec![
        tool_descriptor(
            "list_panels",
            "List Code Buddy Panels, their visibility, and any registered Rust -> WASM visualization Panels.",
            json_object_schema(&[], &[]),
        ),
        tool_descriptor(
            "open_artifact",
            "Open a live http(s) URL, local HTML file, local HTML folder, or WASM directory in the docked Artifact Panel.",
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
                        "Show/hide the left Sidebar Panel",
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
            "Switch the live Code Buddy theme preset (midnight, nord, gruvbox, catppuccin, slate-light) and/or #RRGGBB color overrides.",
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
            "set_buddy_species",
            "Switch a Session's Buddy to a built-in Fitness Frenzy pixel-art character.",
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
                ],
                &["session_id", "species"],
            ),
        ),
        tool_descriptor(
            "set_buddy_sprite",
            "Customize a Session's Buddy with a built-in Fitness Frenzy species, a custom RGBA base64 pixel grid, or clear: true.",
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
                        "custom_rgba",
                        SchemaType::Scalar("object"),
                        "Custom RGBA sprite {width, height, rgba_base64}",
                    ),
                    (
                        "clear",
                        SchemaType::Scalar("boolean"),
                        "Clear sprite override back to default rotation",
                    ),
                ],
                &["session_id"],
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
            "list_sessions",
            "List active Sessions with their Host, status, unread attention flag, linked Ticket, and Buddy.",
            json_object_schema(
                &[
                    (
                        "host_id",
                        SchemaType::Scalar("string"),
                        "Optional Host id filter (e.g. mbp, mini)",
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
                        "Bring the Code Buddy window to the foreground and focus the terminal (default true)",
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
                        "Bring the Code Buddy window to the foreground and focus the terminal (default true)",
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
                    "Bring the Code Buddy window to the foreground when a NeedsAttention Session is found (default true)",
                )],
                &[],
            ),
        ),
        tool_descriptor(
            "activate",
            "Bring the Code Buddy macOS window to the foreground and focus the active terminal pane.",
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
    ];

    if policy.allows(CapabilityTier::Orchestrate) {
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
                        "activate",
                        SchemaType::Scalar("boolean"),
                        "Bring the Code Buddy window to the foreground and focus the terminal (default true)",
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
                    ("agent", SchemaType::Scalar("string"), "Optional agent CLI command (e.g. agy, claude, codex)"),
                ],
                &["ticket_id"],
            ),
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
            "[orchestrate] Capture the visible terminal text snapshot and grid dimensions for a Session (defaults to active Session).",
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
            "quit",
            "[orchestrate] Cleanly quit the running Code Buddy desktop application and unlink control.sock.",
            json_object_schema(&[], &[]),
        ));
    }

    let mut result = BTreeMap::new();
    result.insert("tools".into(), JsonValue::Array(tools));
    JsonValue::Object(result)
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
}

/// Shared MCP schema description listing all built-in Fitness Frenzy Buddy species slugs.
const BUILTIN_SPECIES_SCHEMA_HELP: &str = "Built-in Fitness Frenzy species: mumbo, crypto, lil_coach, jumper, shiney, mr_melts, cake, caky3, mini_coach, bronze, silver, gold, diamond";

/// Extracts and validates the required `species` field against built-in Fitness Frenzy species names and legacy aliases.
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

/// Builds a single MCP `tools/list` tool descriptor object with `name`, `description`, and `inputSchema`.
fn tool_descriptor(name: &str, description: &str, input_schema: JsonValue) -> JsonValue {
    let mut tool = BTreeMap::new();
    tool.insert("name".into(), JsonValue::String(name.into()));
    tool.insert("description".into(), JsonValue::String(description.into()));
    tool.insert("inputSchema".into(), input_schema);
    JsonValue::Object(tool)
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

/// Compile-time gated in-memory `ControlServer` simulator (`PROG-039`, `PROG-045`).
#[cfg(any(test, feature = "sim"))]
pub struct SimControlServer {
    /// In-memory cockpit runtime driving simulated local/remote Sessions and terminals.
    runtime: CockpitRuntime<SimSessionBackend, SimTerminalBackend>,
    /// Simulated Buddy sprite/note state controller mirroring `CockpitShell`.
    buddies: BuddyStateController,
    /// Currently active simulated color theme preset.
    theme_preset: ThemePreset,
    /// Resolved theme color tokens after applying any `set_theme` overrides.
    theme_colors: ThemeColors,
    /// Map of registered WASM Panels keyed by Panel ID.
    wasm_panels: BTreeMap<String, RegisteredWasmPanel>,
    /// Currently loaded registered WASM Panel ID, preserved while the Artifacts tab is hidden.
    active_wasm_id: Option<String>,
    /// Whether any Artifact (URL, local HTML, or WASM) is currently loaded in the simulator.
    has_active_artifact: bool,
    /// Monotonic counter incremented on each Artifact open or reload for test assertions.
    artifact_revision: u64,
    /// Cached simulated Ticket records returned by `list_tickets` and targeted by `dispatch_ticket`.
    ticket_records: Vec<TicketRecord>,
    /// Counter recording how many commands requested foreground macOS window activation.
    window_activations: u64,
    /// Flag set to `true` when `ControlCommand::Quit` is executed in tests.
    quit_requested: bool,
}

#[cfg(any(test, feature = "sim"))]
impl SimControlServer {
    /// Creates a `SimControlServer` initialized with local Host `mbp` and one active shell Session.
    pub fn new_with_local_session() -> Result<Self, CoreError> {
        let size = TerminalSize::new(
            SIM_TERMINAL_COLS,
            SIM_TERMINAL_ROWS,
            SIM_CELL_WIDTH_PX,
            SIM_CELL_HEIGHT_PX,
        )?;
        let local_host = Host::local(HostId::new("mbp"), "MacBook Pro");
        let mut runtime = CockpitRuntime::new(
            local_host,
            SimSessionBackend::new(),
            size,
            |terminal_size| Ok(SimTerminalBackend::new(terminal_size)),
        );
        runtime.spawn_local_session("zsh".into(), Some("/tmp".into()))?;
        Ok(Self {
            runtime,
            buddies: BuddyStateController::new(),
            theme_preset: ThemePreset::Midnight,
            theme_colors: ThemeColors::default(),
            wasm_panels: BTreeMap::new(),
            active_wasm_id: None,
            has_active_artifact: false,
            artifact_revision: 0,
            ticket_records: Vec::new(),
            window_activations: 0,
            quit_requested: false,
        })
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

    /// Returns the currently active `ThemeColors`.
    pub const fn theme_colors(&self) -> ThemeColors {
        self.theme_colors
    }

    /// Replaces the simulated open Ticket records and syncs them into `CockpitController`.
    pub fn set_tickets(&mut self, records: Vec<TicketRecord>) {
        self.ticket_records = records;
        self.sync_tickets();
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
            ControlCommand::ListPanels => Ok(serialize_panels_payload(
                self.runtime.controller().panels(),
                &self.wasm_panels,
                self.active_wasm_id.as_deref(),
            )),
            ControlCommand::OpenArtifact { target, title } => {
                let resolved = ArtifactResolver::resolve_user_input(&target)?;
                let kind = resolved.kind();
                let display_title = title.unwrap_or_else(|| resolved.display_label());
                let resolved_url = match &resolved {
                    crate::artifacts::ResolvedArtifact::Url { url } => url.clone(),
                    _ => format!("http://127.0.0.1:0/{}", resolved.display_label()),
                };
                self.runtime.set_panel_visible(PanelSlot::Artifact, true)?;
                self.has_active_artifact = true;
                self.active_wasm_id = None;
                // Clamp sim revision counter at u64::MAX (`PROG-072`).
                self.artifact_revision = self.artifact_revision.saturating_add(1);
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
                    JsonValue::Integer(i64::try_from(self.artifact_revision).unwrap_or(i64::MAX)),
                );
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
                    self.runtime.set_panel_visible(PanelSlot::Artifact, true)?;
                    self.has_active_artifact = true;
                    self.active_wasm_id = Some(id.clone());
                    // Clamp sim revision counter at u64::MAX (`PROG-072`).
                    self.artifact_revision = self.artifact_revision.saturating_add(1);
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
                if let Some(registered) = self.wasm_panels.get(&target_id).cloned() {
                    let _re_resolved = ArtifactResolver::resolve_target(
                        &ArtifactTarget::WasmModuleDirectory(registered.path),
                    )?;
                    self.runtime.set_panel_visible(PanelSlot::Artifact, true)?;
                    self.has_active_artifact = true;
                    self.active_wasm_id = Some(target_id.clone());
                    // Clamp sim revision counter at u64::MAX (`PROG-072`).
                    self.artifact_revision = self.artifact_revision.saturating_add(1);
                } else if target_id == "artifact" {
                    if !self.has_active_artifact {
                        return Err(ControlError::ExecutionFailed(
                            "no active artifact to reload".into(),
                        ));
                    }
                    // Clamp sim revision counter at u64::MAX (`PROG-072`).
                    self.artifact_revision = self.artifact_revision.saturating_add(1);
                } else {
                    return Err(ControlError::ExecutionFailed(format!(
                        "unknown panel id `{target_id}`"
                    )));
                }
                let mut out = BTreeMap::new();
                out.insert("reloaded".into(), JsonValue::Bool(true));
                out.insert("panel_id".into(), JsonValue::String(target_id));
                out.insert(
                    "revision".into(),
                    JsonValue::Integer(i64::try_from(self.artifact_revision).unwrap_or(i64::MAX)),
                );
                Ok(JsonValue::Object(out))
            }
            ControlCommand::SetLayout {
                preset,
                sidebar,
                buddies_sliver,
                tickets,
                artifact,
            } => apply_layout_to_runtime(
                &mut self.runtime,
                preset,
                sidebar,
                buddies_sliver,
                tickets,
                artifact,
            ),
            ControlCommand::SetTheme { preset, overrides } => Ok(execute_set_theme(
                &mut self.theme_preset,
                &mut self.theme_colors,
                preset,
                &overrides,
            )),
            ControlCommand::SetBuddySprite { session_id, sprite } => apply_buddy_sprite_command(
                self.runtime.controller(),
                &mut self.buddies,
                session_id,
                sprite,
            ),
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
            ControlCommand::FocusSession { target, activate } => {
                let focused_id = match target {
                    FocusTarget::SessionId(session_id) => {
                        self.runtime.focus_session(session_id)?;
                        session_id
                    }
                    FocusTarget::Index(one_based_index) => {
                        self.runtime.focus_session_by_number(one_based_index)?
                    }
                };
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
                let focused_id = self.runtime.focus_next_attention_session();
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
            ControlCommand::CreateSession {
                host_id,
                title,
                working_directory,
                program,
                args,
                activate,
            } => {
                let target_host = host_id.unwrap_or_else(|| HostId::new("mbp"));
                let session_title = title.unwrap_or_else(|| format!("{target_host} session"));
                let session_id = self.runtime.spawn_session(
                    &target_host,
                    session_title.clone(),
                    program,
                    args,
                    working_directory.clone(),
                )?;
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
                out.insert("activated".into(), JsonValue::Bool(activate));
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
                    .find(|candidate| candidate.id == ticket_id)
                    .cloned()
                    .ok_or_else(|| CoreError::UnknownTicket(ticket_id.clone()))?;
                let target_host = match host_id {
                    Some(explicit) => explicit,
                    None => {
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
                };
                let target_agent = agent.unwrap_or_else(|| DEFAULT_DISPATCH_AGENT.to_string());
                let plan = plan_worktree_dispatch(&DispatchRequest {
                    ticket: record,
                    host_id: target_host.clone(),
                    repo_root: format!("/tmp/{}", ticket_id.as_str().replace(['/', '#'], "-")),
                    agent_command: target_agent,
                })?;
                let session_id = self.runtime.spawn_session(
                    &target_host,
                    plan.session_title.clone(),
                    Some(plan.agent_command.clone()),
                    Vec::new(),
                    Some(plan.worktree_path.clone()),
                )?;
                if let Err(err) = self.runtime.link_session_to_ticket(
                    session_id,
                    plan.ticket_id.clone(),
                    Some(plan.buddy_note.clone()),
                ) {
                    let _ = self.runtime.close_session(session_id);
                    return Err(ControlError::Core(err));
                }
                self.sync_tickets();
                let mut out = BTreeMap::new();
                out.insert("session_id".into(), session_id_to_json(session_id));
                out.insert(
                    "ticket_id".into(),
                    JsonValue::String(plan.ticket_id.as_str().into()),
                );
                out.insert("host_id".into(), JsonValue::String(target_host.to_string()));
                out.insert("branch".into(), JsonValue::String(plan.branch_name));
                out.insert(
                    "worktree_path".into(),
                    JsonValue::String(plan.worktree_path),
                );
                Ok(JsonValue::Object(out))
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
            ControlCommand::ReadTerminal { session_id } => {
                execute_read_terminal(&mut self.runtime, session_id)
            }
            ControlCommand::Quit => {
                self.quit_requested = true;
                let mut out = BTreeMap::new();
                out.insert("quitting".into(), JsonValue::Bool(true));
                Ok(JsonValue::Object(out))
            }
        }
    }
}
