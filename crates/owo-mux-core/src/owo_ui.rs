//! Pure `owo-ui://` surface registry, `CenterStageView` state, hardened `0600` `AF_UNIX`
//! HTTP/1.1 client for `owo ui serve-socket`, scoped `owo-artifact://` path validator,
//! offline themed HTML fallback renderer, and Left Sidebar `MENUS` projection.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use crate::agent_detect::DetectedAgentKind;
use crate::ambient::{AmbientCategory, AmbientPreset};
use crate::artifacts::{encode_url_path_segments, mime_type_for_path};
use crate::control::{MAX_UNIX_SOCKET_PATH_BYTES, session_id_to_json};
use crate::HostConnectionStatus;
use crate::domain::{
    BuddySpecies, HostId, Session, SessionFolder, SessionId, TicketId, sanitize_folder_name,
};
use crate::error::CoreError;
#[cfg(unix)]
use crate::host_config::current_euid;
use crate::json::{JsonValue, parse_json};
use crate::mux_apps::{ConfiguredMuxApp, find_matching_session_for_configured_app};
use crate::power::KeepAliveSummary;
use crate::presets::{WorkspacePreset, validate_workspace_preset_slug};
use crate::selection::is_safe_openable_url;
use crate::system_metrics::{
    LoadLevel, SystemMetricsSnapshot, UsageCacheState, classify_load_level, format_bytes,
    format_duration_compact, usage_percent,
};
use crate::session_history::{
    SessionHistoryEntry, SessionTrackerItem, UnattachedPaneItem, format_history_entry_subtitle,
    format_relative_closed_age, format_unattached_pane_subtitle, sanitize_new_session_command,
    tracker_item_live_session_id,
};
use crate::theme::{ThemeColors, format_hex_rgb_color};
use crate::tickets::{
    KanbanBoardColumns, KanbanTicket, RepoSlug, RunbookStepStatus, TicketFilter, TicketRecord,
    TicketsStatusBarView, TicketsStatusTone, project_runbook_progress_popover,
};

/// Custom URI scheme handled by OwO Mux's Center Stage `WKURLSchemeHandler` for `owo ui`.
pub const OWO_UI_SCHEME: &str = "owo-ui";
/// Custom URI scheme handled by OwO Mux's Center Stage `WKURLSchemeHandler` for built-in workspace views.
pub const OWO_MUX_SCHEME: &str = "owo-mux";
/// Custom URI scheme handled by OwO Mux's Center Stage `WKURLSchemeHandler` for scoped local HTML artifacts.
pub const OWO_ARTIFACT_SCHEME: &str = "owo-artifact";
/// Canonical macOS relative path under `$HOME` for `owo ui serve-socket`'s `0600` Unix domain socket.
pub const OWO_UI_SOCKET_RELATIVE_PATH: &str = "Library/Application Support/owo/ui.sock";
/// Strict Content-Security-Policy header enforced on every `owo-ui://` response (zero remote network loads).
pub const OWO_UI_STRICT_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";
/// Strict Content-Security-Policy header enforced on every in-app `owo-mux://` response (zero network access).
pub const OWO_MUX_BUILT_IN_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src 'none'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";
/// Maximum byte length of a single JS -> Rust IPC payload received from a built-in `owo-mux://` WebView (`64 KiB`).
pub const MAX_BUILTIN_WEBVIEW_IPC_BYTES: usize = 64 * 1024;
/// Maximum byte length of a built-in WebView IPC action name.
pub const MAX_BUILTIN_ACTION_NAME_BYTES: usize = 64;
/// Maximum request body size accepted for `POST` API calls over `ui.sock` (`64 KiB`, matching `owo-control`'s `ui_guard.rs`).
pub const OWO_UI_MAX_POST_BODY_BYTES: usize = 64 * 1024;
/// Maximum HTTP response payload size read from `ui.sock` (`4 MiB` fail-closed bound).
pub const OWO_UI_MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// Per-request read/write timeout in milliseconds for `ui.sock` HTTP/1.1 calls (`2 s`).
pub const OWO_UI_SOCKET_IO_TIMEOUT_MS: u64 = 2_000;
/// Read buffer chunk size in bytes used while streaming bounded responses from `ui.sock`.
const OWO_UI_READ_CHUNK_BYTES: usize = 8192;
/// Context string tagged on `CoreError::BackendFailure` when `ui.sock` is absent or refusing connections (eligible for lazy spawn).
pub const OWO_UI_SOCKET_UNAVAILABLE_CONTEXT: &str = "owo-ui socket unavailable";
/// Context string tagged on `CoreError::BackendFailure` when `ui.sock` fails security validation (never triggers auto-spawn).
pub const OWO_UI_SOCKET_SECURITY_CONTEXT: &str = "owo-ui socket security";
/// Exact POSIX permission mode required on `ui.sock` (`0600`).
#[cfg(unix)]
const REQUIRED_OWO_UI_SOCKET_MODE: u32 = 0o600;
/// Full 12-bit POSIX permission mask verified on `ui.sock`.
#[cfg(unix)]
const POSIX_MODE_MASK: u32 = 0o7777;
/// Group/other permission bits forbidden on `ui.sock`'s parent directory (`0700` required).
#[cfg(unix)]
const GROUP_AND_OTHER_PERMISSION_BITS: u32 = 0o077;
/// Trusted local `owo` CLI install locations checked strictly without consulting `$PATH`.
const TRUSTED_HOME_OWO_CLI_PATHS: [&str; 2] = [".local/bin/owo", ".cargo/bin/owo"];
/// Trusted Homebrew absolute path checked strictly without consulting `$PATH`.
pub(crate) const TRUSTED_HOMEBREW_OWO_CLI_PATH: &str = "/opt/homebrew/bin/owo";

/// Compile-time allowlist of `owo ui` product surfaces reachable via `owo-ui://<surface>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OwOUiSurface {
    /// Unified OwO Control configuration and theme surface (`owo-ui://config/`).
    Config,
    /// OwO Mux cockpit preferences surface (`owo-ui://mux/`).
    Mux,
    /// OwO Speak dictation & vault settings surface (`owo-ui://speak/`).
    Speak,
    /// OwO Hardware surface (`owo-ui://hardware/`).
    Hardware,
    /// OwO Macros automation surface (`owo-ui://macros/`).
    Macros,
    /// OwO Maker design & fabrication surface (`owo-ui://maker/`).
    Maker,
    /// OwO Harness agent orchestration & audit surface (`owo-ui://harness/`).
    Harness,
    /// OwO Line installer surface (`owo-ui://install/`).
    Install,
    /// OwO pending action approvals surface (`owo-ui://approve/`).
    Approve,
    /// OwO Print queue and printer settings surface (`owo-ui://print/`).
    Print,
    /// OwO Room collaborative session surface (`owo-ui://room/`).
    Room,
    /// OwO Pixel canvas and sprite studio surface (`owo-ui://pixel/`).
    Pixel,
    /// OwO Engine game and simulation studio surface (`owo-ui://engine/`).
    Engine,
}

impl OwOUiSurface {
    /// Canonical ordered list of every allowed `owo ui` surface.
    pub const ALL: [Self; 13] = [
        Self::Config,
        Self::Mux,
        Self::Speak,
        Self::Hardware,
        Self::Macros,
        Self::Maker,
        Self::Harness,
        Self::Install,
        Self::Approve,
        Self::Print,
        Self::Room,
        Self::Pixel,
        Self::Engine,
    ];

    /// Parses a canonical surface slug (`config|mux|speak|hardware|macros|maker|harness|install|approve|print|room|pixel|engine`), rejecting arbitrary values.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "config" => Some(Self::Config),
            "mux" => Some(Self::Mux),
            "speak" => Some(Self::Speak),
            "hardware" => Some(Self::Hardware),
            "macros" => Some(Self::Macros),
            "maker" => Some(Self::Maker),
            "harness" => Some(Self::Harness),
            "install" => Some(Self::Install),
            "approve" => Some(Self::Approve),
            "print" => Some(Self::Print),
            "room" => Some(Self::Room),
            "pixel" => Some(Self::Pixel),
            "engine" => Some(Self::Engine),
            _ => None,
        }
    }

    /// Lowercase wire slug shared across CLI, MCP, and `owo-ui://<surface>/` URIs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Mux => "mux",
            Self::Speak => "speak",
            Self::Hardware => "hardware",
            Self::Macros => "macros",
            Self::Maker => "maker",
            Self::Harness => "harness",
            Self::Install => "install",
            Self::Approve => "approve",
            Self::Print => "print",
            Self::Room => "room",
            Self::Pixel => "pixel",
            Self::Engine => "engine",
        }
    }

    /// Concise UI-visible display label rendered in the Left Sidebar `MENUS` section and Center Stage header.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Config => "OwO Control",
            Self::Mux => "Settings",
            Self::Speak => "OwO Speak",
            Self::Hardware => "OwO Hardware",
            Self::Macros => "OwO Macros",
            Self::Maker => "OwO Maker",
            Self::Harness => "OwO Harness",
            Self::Install => "Install Products",
            Self::Approve => "Approvals",
            Self::Print => "OwO Print",
            Self::Room => "OwO Room",
            Self::Pixel => "OwO Pixel",
            Self::Engine => "OwO Engine",
        }
    }

    /// Returns the canonical entry URI (`owo-ui://<surface>/`) loaded into Center Stage `WKWebView`.
    pub fn uri(self) -> String {
        format!("{OWO_UI_SCHEME}://{}/", self.as_str())
    }

    /// Serializes this surface to its canonical JSON string representation.
    pub fn to_json(self) -> JsonValue {
        JsonValue::String(self.as_str().to_string())
    }

    /// Deserializes a surface from a JSON string value.
    pub fn from_json(value: &JsonValue) -> Option<Self> {
        value.as_str().and_then(Self::parse)
    }
}

impl fmt::Display for OwOUiSurface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Maximum byte length of an `owo ui <surface>/<path>` deep-link route path.
pub const OWO_UI_MAX_ROUTE_PATH_BYTES: usize = 128;

/// Validates an `owo ui <surface>/<path>` deep-link route: `/`-joined non-empty segments of ASCII
/// alphanumerics, `-` and `_`, at most `OWO_UI_MAX_ROUTE_PATH_BYTES` bytes, so `..`, schemes,
/// percent-encoding and leading/trailing slashes are all rejected.
pub fn validate_owo_ui_route_path(raw: &str) -> Result<String, CoreError> {
    let valid = !raw.is_empty()
        && raw.len() <= OWO_UI_MAX_ROUTE_PATH_BYTES
        && raw.split('/').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        });
    if valid {
        Ok(raw.to_string())
    } else {
        Err(CoreError::InvalidConfig {
            key: "path".into(),
            message: format!(
                "invalid owo ui path `{}` (expected `/`-separated segments of [A-Za-z0-9_-], at most {OWO_UI_MAX_ROUTE_PATH_BYTES} bytes)",
                raw.escape_default()
            ),
        })
    }
}

/// What an `owo ui` webview Session shows: an allowlisted surface plus an optional deep-link route.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OwOUiWebViewTarget {
    /// Allowlisted product surface.
    pub surface: OwOUiSurface,
    /// Optional validated client-side route (for example `jobs` or `setup/keys`).
    pub path: Option<String>,
}

impl OwOUiWebViewTarget {
    /// Builds a target, treating a blank `path` as none and validating the rest with `validate_owo_ui_route_path`.
    pub fn new(surface: OwOUiSurface, path: Option<&str>) -> Result<Self, CoreError> {
        let path = match path.map(str::trim).filter(|raw| !raw.is_empty()) {
            Some(raw) => Some(validate_owo_ui_route_path(raw)?),
            None => None,
        };
        Ok(Self { surface, path })
    }

    /// Entry URI loaded into the `WKWebView`; the route rides in the fragment so `ui.sock` still serves `/<surface>`.
    pub fn uri(&self) -> String {
        match &self.path {
            Some(path) => format!("{}#/{path}", self.surface.uri()),
            None => self.surface.uri(),
        }
    }

    /// Sidebar and header title: the surface label, plus ` · <path>` for deep links.
    pub fn title(&self) -> String {
        match &self.path {
            Some(path) => format!("{} · {path}", self.surface.label()),
            None => self.surface.label().to_string(),
        }
    }

    /// Serializes as `{"surface": "...", "path": "..." | null}`.
    pub fn to_json(&self) -> JsonValue {
        let mut map = std::collections::BTreeMap::new();
        map.insert("surface".into(), self.surface.to_json());
        map.insert(
            "path".into(),
            self.path
                .as_ref()
                .map_or(JsonValue::Null, |path| JsonValue::String(path.clone())),
        );
        JsonValue::Object(map)
    }

    /// Parses `to_json` output, re-validating both fields; `None` on anything invalid.
    pub fn from_json(value: &JsonValue) -> Option<Self> {
        let surface = OwOUiSurface::from_json(value.get("surface")?)?;
        let path = match value.get("path") {
            None | Some(JsonValue::Null) => None,
            Some(raw) => Some(raw.as_str()?),
        };
        Self::new(surface, path).ok()
    }
}

/// Compile-time allowlist of built-in OwO Mux workspace views served in-app via `owo-mux://<slug>/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MuxBuiltInSurface {
    /// Full-window Kanban board view (`owo-mux://kanban/`).
    Kanban,
    /// Full-window System Monitor view (`owo-mux://system-monitor/`).
    SystemMonitor,
    /// Full-window Session Tracker view (`owo-mux://session-tracker/`).
    SessionTracker,
    /// Full-window Ambient configuration view (`owo-mux://ambient/`).
    Ambient,
}

impl MuxBuiltInSurface {
    /// Canonical ordered list of every built-in `owo-mux://` surface.
    pub const ALL: [Self; 4] = [
        Self::Kanban,
        Self::SystemMonitor,
        Self::SessionTracker,
        Self::Ambient,
    ];

    /// Parses a canonical built-in surface slug (`kanban`, `system-monitor`, `session-tracker`, `ambient`), rejecting arbitrary values.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "kanban" => Some(Self::Kanban),
            "system-monitor" => Some(Self::SystemMonitor),
            "session-tracker" => Some(Self::SessionTracker),
            "ambient" => Some(Self::Ambient),
            _ => None,
        }
    }

    /// Lowercase URL-safe slug used as the `owo-mux://<slug>/` authority and JSON wire value.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Kanban => "kanban",
            Self::SystemMonitor => "system-monitor",
            Self::SessionTracker => "session-tracker",
            Self::Ambient => "ambient",
        }
    }

    /// Alias for [`Self::slug`] matching `OwOUiSurface::as_str`.
    pub const fn as_str(self) -> &'static str {
        self.slug()
    }

    /// Canonical route path (`/<slug>`) for this built-in surface.
    pub const fn route(self) -> &'static str {
        match self {
            Self::Kanban => "/kanban",
            Self::SystemMonitor => "/system-monitor",
            Self::SessionTracker => "/session-tracker",
            Self::Ambient => "/ambient",
        }
    }

    /// Human-readable display title rendered in the Sidebar Session row and Center Stage header.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Kanban => "Kanban",
            Self::SystemMonitor => "System Monitor",
            Self::SessionTracker => "Session Tracker",
            Self::Ambient => "Ambient",
        }
    }

    /// Alias for [`Self::title`] matching `OwOUiSurface::label`.
    pub const fn label(self) -> &'static str {
        self.title()
    }

    /// Canonical entry URI (`owo-mux://<slug>/`) loaded into Center Stage `WKWebView`.
    pub fn uri(self) -> String {
        format!("{OWO_MUX_SCHEME}://{}/", self.slug())
    }

    /// Serializes this built-in surface to its canonical JSON string representation.
    pub fn to_json(self) -> JsonValue {
        JsonValue::String(self.slug().to_string())
    }

    /// Deserializes a built-in surface from a JSON string value.
    pub fn from_json(value: &JsonValue) -> Option<Self> {
        value.as_str().and_then(Self::parse)
    }
}

impl fmt::Display for MuxBuiltInSurface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.slug())
    }
}

/// Typed JS -> Rust IPC message sent by a built-in `owo-mux://` WebView via `window.ipc.postMessage`.
#[derive(Debug, Clone, PartialEq)]
pub enum BuiltInWebViewMessage {
    /// Sent by the built-in page once its DOM and `window.__owoMuxUpdate` handler are ready.
    Ready {
        /// Built-in surface that finished loading.
        surface: MuxBuiltInSurface,
    },
    /// Requests a fresh state snapshot push for `surface`.
    RequestRefresh {
        /// Built-in surface requesting a refresh.
        surface: MuxBuiltInSurface,
    },
    /// Requests focusing an existing Session in `CockpitShell`.
    FocusSession {
        /// Target Session identifier to focus.
        session_id: SessionId,
    },
    /// Requests closing the active built-in WebView Session for `surface`.
    CloseSurface {
        /// Built-in surface requesting close.
        surface: MuxBuiltInSurface,
    },
    /// Validated extensible surface action (`name` restricted to `[a-z0-9_-]`) for follow-up views.
    Action {
        /// Built-in surface emitting the action.
        surface: MuxBuiltInSurface,
        /// Validated lowercase action identifier.
        name: String,
        /// Structured JSON payload attached to the action (defaults to `JsonValue::Null`).
        payload: JsonValue,
    },
}

/// Validates a built-in WebView IPC action identifier (`1..=64` ASCII `[a-z0-9_-]`).
fn validate_built_in_action_name(raw: &str) -> Result<String, CoreError> {
    if raw.is_empty()
        || raw.len() > MAX_BUILTIN_ACTION_NAME_BYTES
        || !raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(CoreError::InvalidConfig {
            key: "ipc.name".into(),
            message: format!(
                "invalid built-in webview action name `{}` (expected 1..={MAX_BUILTIN_ACTION_NAME_BYTES} chars of [a-z0-9_-])",
                raw.escape_default()
            ),
        });
    }
    Ok(raw.to_string())
}

impl BuiltInWebViewMessage {
    /// Returns the built-in surface carried by this message, or `None` for surface-agnostic messages (`FocusSession`).
    pub const fn surface(&self) -> Option<MuxBuiltInSurface> {
        match self {
            Self::Ready { surface }
            | Self::RequestRefresh { surface }
            | Self::CloseSurface { surface }
            | Self::Action { surface, .. } => Some(*surface),
            Self::FocusSession { .. } => None,
        }
    }

    /// Parses and validates a raw UTF-8 JSON IPC payload from `window.ipc.postMessage`.
    pub fn from_json_str(raw: &str) -> Result<Self, CoreError> {
        if raw.len() > MAX_BUILTIN_WEBVIEW_IPC_BYTES {
            return Err(CoreError::InvalidConfig {
                key: "ipc".into(),
                message: format!(
                    "built-in webview IPC payload exceeds {MAX_BUILTIN_WEBVIEW_IPC_BYTES} bytes"
                ),
            });
        }
        let value = parse_json(raw).map_err(|err| CoreError::InvalidConfig {
            key: "ipc".into(),
            message: format!("invalid JSON in built-in webview IPC message: {err}"),
        })?;
        Self::from_json(&value)
    }

    /// Parses and validates a structured `JsonValue` IPC message.
    pub fn from_json(value: &JsonValue) -> Result<Self, CoreError> {
        let obj = value.as_object().ok_or_else(|| CoreError::InvalidConfig {
            key: "ipc".into(),
            message: "built-in webview IPC message must be a JSON object".into(),
        })?;
        let kind = obj.get("type").and_then(JsonValue::as_str).ok_or_else(|| {
            CoreError::InvalidConfig {
                key: "ipc.type".into(),
                message: "built-in webview IPC message requires a string `type`".into(),
            }
        })?;
        let parse_surface = || {
            obj.get("surface")
                .and_then(MuxBuiltInSurface::from_json)
                .ok_or_else(|| CoreError::InvalidConfig {
                    key: "ipc.surface".into(),
                    message: "built-in webview IPC message requires a valid `surface`".into(),
                })
        };
        match kind {
            "ready" => Ok(Self::Ready {
                surface: parse_surface()?,
            }),
            "request_refresh" => Ok(Self::RequestRefresh {
                surface: parse_surface()?,
            }),
            "focus_session" => {
                let raw_id = obj
                    .get("session_id")
                    .and_then(JsonValue::as_u64)
                    .filter(|id| *id > 0)
                    .ok_or_else(|| CoreError::InvalidConfig {
                        key: "ipc.session_id".into(),
                        message: "focus_session requires a positive integer `session_id`".into(),
                    })?;
                Ok(Self::FocusSession {
                    session_id: SessionId::new(raw_id),
                })
            }
            "close_surface" => Ok(Self::CloseSurface {
                surface: parse_surface()?,
            }),
            "action" => {
                let surface = parse_surface()?;
                let raw_name = obj.get("name").and_then(JsonValue::as_str).ok_or_else(|| {
                    CoreError::InvalidConfig {
                        key: "ipc.name".into(),
                        message: "action requires a string `name`".into(),
                    }
                })?;
                let name = validate_built_in_action_name(raw_name)?;
                let payload = obj.get("payload").cloned().unwrap_or(JsonValue::Null);
                Ok(Self::Action {
                    surface,
                    name,
                    payload,
                })
            }
            other => Err(CoreError::InvalidConfig {
                key: "ipc.type".into(),
                message: format!(
                    "unknown built-in webview IPC message type `{}`",
                    other.escape_default()
                ),
            }),
        }
    }

    /// Serializes this typed IPC message to its canonical JSON wire representation.
    pub fn to_json(&self) -> JsonValue {
        let mut map = std::collections::BTreeMap::new();
        match self {
            Self::Ready { surface } => {
                map.insert("type".into(), JsonValue::String("ready".into()));
                map.insert("surface".into(), surface.to_json());
            }
            Self::RequestRefresh { surface } => {
                map.insert("type".into(), JsonValue::String("request_refresh".into()));
                map.insert("surface".into(), surface.to_json());
            }
            Self::FocusSession { session_id } => {
                map.insert("type".into(), JsonValue::String("focus_session".into()));
                map.insert(
                    "session_id".into(),
                    crate::control::session_id_to_json(*session_id),
                );
            }
            Self::CloseSurface { surface } => {
                map.insert("type".into(), JsonValue::String("close_surface".into()));
                map.insert("surface".into(), surface.to_json());
            }
            Self::Action {
                surface,
                name,
                payload,
            } => {
                map.insert("type".into(), JsonValue::String("action".into()));
                map.insert("surface".into(), surface.to_json());
                map.insert("name".into(), JsonValue::String(name.clone()));
                map.insert("payload".into(), payload.clone());
            }
        }
        JsonValue::Object(map)
    }
}

/// Encodes a safe JavaScript snippet that pushes `snapshot` into `window.__owoMuxUpdate(snapshot)`.
pub fn encode_built_in_webview_update_script(snapshot: &JsonValue) -> String {
    let serialized = snapshot
        .to_json_string()
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
        .replace("</", "<\\/");
    format!("window.__owoMuxUpdate && window.__owoMuxUpdate({serialized});")
}

/// Active view occupying the Center Stage main pane (either the live Terminal or a pooled `WKWebView`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CenterStageView {
    /// Active Session PTY/tmux terminal canvas (default).
    #[default]
    Terminal,
    /// The active Session is an `owo ui` webview Session; its `owo-ui://` page is served over `0600` `AF_UNIX`.
    WebViewSession {
        /// The webview Session this view belongs to.
        session_id: SessionId,
        /// Surface and route the Session shows.
        target: OwOUiWebViewTarget,
    },
    /// The active Session is a built-in in-app `owo-mux://` webview Session (no external server).
    BuiltInWebViewSession {
        /// The built-in webview Session this view belongs to.
        session_id: SessionId,
        /// Built-in workspace surface rendered in-app.
        surface: MuxBuiltInSurface,
    },
    /// Validated local HTML artifact rendered inside Center Stage via scoped `owo-artifact://`.
    Artifact {
        /// Canonical local filesystem path to the HTML entry file.
        path: PathBuf,
        /// Human-readable title displayed in the Center Stage header and Left Sidebar `MENUS`.
        title: String,
    },
}

impl CenterStageView {
    /// Returns `true` when the active terminal canvas owns the Center Stage pane.
    pub const fn is_terminal(&self) -> bool {
        matches!(self, Self::Terminal)
    }

    /// Returns the active `OwOUiSurface`, or `None` when Terminal, built-in, or Artifact is active.
    pub const fn surface(&self) -> Option<OwOUiSurface> {
        match self {
            Self::WebViewSession { target, .. } => Some(target.surface),
            Self::Terminal | Self::BuiltInWebViewSession { .. } | Self::Artifact { .. } => None,
        }
    }

    /// Returns the active built-in `MuxBuiltInSurface`, or `None` for other views.
    pub const fn built_in_surface(&self) -> Option<MuxBuiltInSurface> {
        match self {
            Self::BuiltInWebViewSession { surface, .. } => Some(*surface),
            Self::Terminal | Self::WebViewSession { .. } | Self::Artifact { .. } => None,
        }
    }

    /// Returns the owning `SessionId` when this view is a WebView Session (`owo-ui://` or `owo-mux://`).
    pub const fn webview_session_id(&self) -> Option<SessionId> {
        match self {
            Self::WebViewSession { session_id, .. }
            | Self::BuiltInWebViewSession { session_id, .. } => Some(*session_id),
            Self::Terminal | Self::Artifact { .. } => None,
        }
    }

    /// Returns the active local Artifact file path, or `None` when Terminal or a WebView Session is active.
    pub fn artifact_path(&self) -> Option<&Path> {
        match self {
            Self::Artifact { path, .. } => Some(path.as_path()),
            Self::Terminal | Self::WebViewSession { .. } | Self::BuiltInWebViewSession { .. } => {
                None
            }
        }
    }

    /// Returns a concise display title for the active Center Stage view.
    pub fn title(&self) -> String {
        match self {
            Self::Terminal => "Terminal".to_string(),
            Self::WebViewSession { target, .. } => target.title(),
            Self::BuiltInWebViewSession { surface, .. } => surface.title().to_string(),
            Self::Artifact { title, path } => {
                let trimmed = title.trim();
                if !trimmed.is_empty() {
                    trimmed.to_string()
                } else {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("Artifact")
                        .to_string()
                }
            }
        }
    }

    /// Stable lowercase wire kind string (`terminal`, `webview_session`, `built_in_webview_session`, or `artifact`) for `get_state`.
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::WebViewSession { .. } => "webview_session",
            Self::BuiltInWebViewSession { .. } => "built_in_webview_session",
            Self::Artifact { .. } => "artifact",
        }
    }

    /// Serializes this Center Stage state for `get_state`'s `"center_view"` object.
    pub fn to_json(&self) -> JsonValue {
        let mut map = std::collections::BTreeMap::new();
        map.insert("kind".into(), JsonValue::String(self.kind_str().into()));
        map.insert(
            "surface".into(),
            match self.surface() {
                Some(surface) => surface.to_json(),
                None => JsonValue::Null,
            },
        );
        map.insert(
            "built_in_surface".into(),
            match self.built_in_surface() {
                Some(surface) => surface.to_json(),
                None => JsonValue::Null,
            },
        );
        let (session_id, path) = match self {
            Self::WebViewSession { session_id, target } => (
                crate::control::session_id_to_json(*session_id),
                target
                    .path
                    .as_ref()
                    .map_or(JsonValue::Null, |path| JsonValue::String(path.clone())),
            ),
            Self::BuiltInWebViewSession { session_id, .. } => (
                crate::control::session_id_to_json(*session_id),
                JsonValue::Null,
            ),
            Self::Terminal | Self::Artifact { .. } => (JsonValue::Null, JsonValue::Null),
        };
        map.insert("session_id".into(), session_id);
        map.insert("path".into(), path);
        map.insert(
            "artifact_path".into(),
            match self.artifact_path() {
                Some(path) => JsonValue::String(path.to_string_lossy().into_owned()),
                None => JsonValue::Null,
            },
        );
        map.insert("title".into(), JsonValue::String(self.title()));
        JsonValue::Object(map)
    }
}

/// Center Stage view a Session owns: `BuiltInWebViewSession` for an `owo-mux://` Session, `WebViewSession` for `owo-ui://`, else `Terminal`.
pub fn center_view_for_session(session: Option<&Session>) -> CenterStageView {
    let Some(session) = session else {
        return CenterStageView::Terminal;
    };
    if let Some(surface) = session.built_in_webview {
        return CenterStageView::BuiltInWebViewSession {
            session_id: session.id,
            surface,
        };
    }
    if let Some(target) = session.webview.clone() {
        return CenterStageView::WebViewSession {
            session_id: session.id,
            target,
        };
    }
    CenterStageView::Terminal
}

/// Decoded HTTP/1.1 response received over `ui.sock`, always paired with `OWO_UI_STRICT_CSP`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwOUiHttpResponse {
    /// HTTP status code (for example `200`, `400`, `403`, `404`).
    pub status: u16,
    /// Sanitized `Content-Type` header value defaulting to `application/octet-stream`.
    pub content_type: String,
    /// Strict Content-Security-Policy header enforced unconditionally on every response.
    pub csp: &'static str,
    /// Raw HTTP response body bytes.
    pub body: Vec<u8>,
}

/// Returns `true` when `err` represents an absent or refusing `ui.sock` eligible for lazy `owo ui serve-socket` launch.
pub fn is_owo_ui_socket_unavailable_error(err: &CoreError) -> bool {
    matches!(
        err,
        CoreError::BackendFailure { context, .. } if context == OWO_UI_SOCKET_UNAVAILABLE_CONTEXT
    )
}

/// Returns `true` when `raw` contains any percent-encoded traversal or delimiter byte (`%2e`, `%2f`, `%5c`, `%00`) case-insensitively.
fn contains_forbidden_percent_encoding(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        if bytes[i] == b'%' {
            let h1 = bytes[i + 1].to_ascii_lowercase();
            let h2 = bytes[i + 2].to_ascii_lowercase();
            if matches!(
                (h1, h2),
                (b'2', b'e') | (b'2', b'f') | (b'5', b'c') | (b'0', b'0')
            ) {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Returns `true` when `raw` contains ASCII control bytes (including NUL, CR, LF) or backslashes.
fn contains_control_or_backslash(raw: &str) -> bool {
    raw.bytes().any(|b| b < 0x20 || b == 0x7f || b == b'\\')
}

/// Rejects any path component containing `.` or `..` traversal segments.
fn path_has_traversal_segment(path: &str) -> bool {
    path.split('/')
        .any(|segment| segment == "." || segment == ".." || segment.contains(".."))
}

/// Parses and fail-closed validates an `owo-ui://` URI into `(OwOUiSurface, http_request_target)`.
///
/// Maps empty path or `/` to `/<surface>` (preserving optional `?query`), and preserves valid
/// asset/API subpaths such as `/tokens/tokens.css`, `/api/config`, or `/speak` verbatim.
pub fn parse_owo_ui_request_target(uri: &str) -> Result<(OwOUiSurface, String), CoreError> {
    if uri.is_empty() || contains_control_or_backslash(uri) {
        return Err(CoreError::backend(
            "owo-ui URI",
            "URI is empty or contains forbidden control/backslash bytes",
        ));
    }

    let without_fragment = uri.split('#').next().unwrap_or(uri);
    let prefix = format!("{OWO_UI_SCHEME}://");
    let head = without_fragment
        .get(..prefix.len())
        .ok_or_else(|| CoreError::backend("owo-ui URI", "URI must use the owo-ui:// scheme"))?;
    if !head.eq_ignore_ascii_case(&prefix) {
        return Err(CoreError::backend(
            "owo-ui URI",
            "URI must use the owo-ui:// scheme",
        ));
    }
    let after_scheme = &without_fragment[prefix.len()..];

    let authority_end = after_scheme.find(['/', '?']).unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains(':')
        || authority.bytes().any(|b| b.is_ascii_whitespace())
    {
        return Err(CoreError::backend(
            "owo-ui URI",
            "URI authority must be a bare allowed owo-ui surface name",
        ));
    }
    let surface = OwOUiSurface::parse(authority).ok_or_else(|| {
        CoreError::backend(
            "owo-ui URI",
            format!("unknown owo-ui surface `{authority}`"),
        )
    })?;

    let remainder = &after_scheme[authority_end..];
    let (raw_path, raw_query) = match remainder.find('?') {
        Some(idx) => (&remainder[..idx], Some(&remainder[idx + 1..])),
        None => (remainder, None),
    };

    if contains_forbidden_percent_encoding(raw_path) || path_has_traversal_segment(raw_path) {
        return Err(CoreError::backend(
            "owo-ui URI",
            "URI path contains forbidden traversal or encoded path separators",
        ));
    }
    if let Some(query) = raw_query
        && contains_forbidden_percent_encoding(query)
    {
        return Err(CoreError::backend(
            "owo-ui URI",
            "URI query contains forbidden encoded path traversal bytes",
        ));
    }

    let mapped_path = if raw_path.is_empty() || raw_path == "/" {
        format!("/{}", surface.as_str())
    } else if raw_path.starts_with('/') {
        raw_path.to_string()
    } else {
        return Err(CoreError::backend(
            "owo-ui URI",
            "URI path must begin with `/`",
        ));
    };

    let target = match raw_query {
        Some(query) => format!("{mapped_path}?{query}"),
        None => mapped_path,
    };
    Ok((surface, target))
}

/// Parses and fail-closed validates an `owo-mux://<slug>/` URI into a [`MuxBuiltInSurface`].
pub fn parse_owo_mux_request_surface(uri: &str) -> Result<MuxBuiltInSurface, CoreError> {
    if uri.is_empty() || contains_control_or_backslash(uri) {
        return Err(CoreError::backend(
            "owo-mux URI",
            "URI is empty or contains forbidden control/backslash bytes",
        ));
    }

    let without_fragment = uri.split('#').next().unwrap_or(uri);
    let prefix = format!("{OWO_MUX_SCHEME}://");
    let head = without_fragment
        .get(..prefix.len())
        .ok_or_else(|| CoreError::backend("owo-mux URI", "URI must use the owo-mux:// scheme"))?;
    if !head.eq_ignore_ascii_case(&prefix) {
        return Err(CoreError::backend(
            "owo-mux URI",
            "URI must use the owo-mux:// scheme",
        ));
    }
    let after_scheme = &without_fragment[prefix.len()..];
    let authority_end = after_scheme.find(['/', '?']).unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains(':')
        || authority.bytes().any(|b| b.is_ascii_whitespace())
    {
        return Err(CoreError::backend(
            "owo-mux URI",
            "URI authority must be a bare allowed owo-mux surface slug",
        ));
    }
    let surface = MuxBuiltInSurface::parse(authority).ok_or_else(|| {
        CoreError::backend(
            "owo-mux URI",
            format!("unknown owo-mux built-in surface `{authority}`"),
        )
    })?;

    let remainder = &after_scheme[authority_end..];
    let (raw_path, raw_query) = match remainder.find('?') {
        Some(idx) => (&remainder[..idx], Some(&remainder[idx + 1..])),
        None => (remainder, None),
    };
    if contains_forbidden_percent_encoding(raw_path) || path_has_traversal_segment(raw_path) {
        return Err(CoreError::backend(
            "owo-mux URI",
            "URI path contains forbidden traversal or encoded path separators",
        ));
    }
    if let Some(query) = raw_query
        && contains_forbidden_percent_encoding(query)
    {
        return Err(CoreError::backend(
            "owo-mux URI",
            "URI query contains forbidden encoded path traversal bytes",
        ));
    }
    if !raw_path.is_empty() && raw_path != "/" {
        return Err(CoreError::backend(
            "owo-mux URI",
            format!("unsupported owo-mux subpath `{raw_path}`"),
        ));
    }
    Ok(surface)
}

/// Builds the canonical scoped `owo-artifact://local/<encoded-relative-path>` URI for a local HTML entry file.
pub fn build_owo_artifact_uri(relative_path: &str) -> String {
    let trimmed = relative_path.trim_start_matches('/');
    let encoded = encode_url_path_segments(trimmed);
    format!("{OWO_ARTIFACT_SCHEME}://local/{encoded}")
}

/// Decodes a single percent-encoded UTF-8 URI path segment, failing closed on invalid hex or invalid UTF-8.
fn percent_decode_utf8(input: &str) -> Result<String, CoreError> {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(CoreError::backend(
                    "owo-artifact URI",
                    "truncated percent-encoding in artifact URI",
                ));
            }
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            let (Some(hi), Some(lo)) = (hi, lo) else {
                return Err(CoreError::backend(
                    "owo-artifact URI",
                    "invalid percent-encoding hex in artifact URI",
                ));
            };
            let value = u8::try_from((hi << 4) | lo).map_err(|_| {
                CoreError::backend("owo-artifact URI", "percent-encoded byte out of range")
            })?;
            decoded.push(value);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(decoded)
        .map_err(|_| CoreError::backend("owo-artifact URI", "artifact URI path is not valid UTF-8"))
}

/// Parses and validates an `owo-artifact://local/<relative-path>` URI, rejecting traversal and foreign hosts.
pub fn parse_owo_artifact_request_path(uri: &str) -> Result<String, CoreError> {
    if uri.is_empty() || contains_control_or_backslash(uri) {
        return Err(CoreError::backend(
            "owo-artifact URI",
            "URI is empty or contains forbidden control/backslash bytes",
        ));
    }
    let without_fragment = uri.split('#').next().unwrap_or(uri);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    let prefix = format!("{OWO_ARTIFACT_SCHEME}://local/");
    let head = without_query.get(..prefix.len()).ok_or_else(|| {
        CoreError::backend(
            "owo-artifact URI",
            "URI must begin with owo-artifact://local/",
        )
    })?;
    if !head.eq_ignore_ascii_case(&prefix) {
        return Err(CoreError::backend(
            "owo-artifact URI",
            "URI must begin with owo-artifact://local/",
        ));
    }
    let raw_rel = &without_query[prefix.len()..];
    if raw_rel.is_empty() || contains_forbidden_percent_encoding(raw_rel) {
        return Err(CoreError::backend(
            "owo-artifact URI",
            "artifact path is empty or contains forbidden encoded traversal",
        ));
    }
    let decoded = percent_decode_utf8(raw_rel)?;
    if decoded.is_empty()
        || decoded.starts_with('/')
        || contains_control_or_backslash(&decoded)
        || path_has_traversal_segment(&decoded)
    {
        return Err(CoreError::backend(
            "owo-artifact URI",
            "artifact path contains forbidden traversal or control characters",
        ));
    }
    Ok(decoded)
}

/// Resolves `relative_path` strictly inside canonicalized `root_dir`, rejecting symlinks escaping `root_dir`.
pub fn resolve_scoped_artifact_file(
    root_dir: &Path,
    relative_path: &str,
) -> Result<(PathBuf, &'static str), CoreError> {
    if relative_path.is_empty()
        || relative_path.starts_with('/')
        || contains_control_or_backslash(relative_path)
        || path_has_traversal_segment(relative_path)
    {
        return Err(CoreError::backend(
            "owo-artifact path",
            "invalid relative artifact path",
        ));
    }
    let canonical_root = fs::canonicalize(root_dir).map_err(|err| {
        CoreError::backend(
            "owo-artifact root",
            format!("failed to canonicalize {}: {err}", root_dir.display()),
        )
    })?;
    let candidate = canonical_root.join(relative_path);
    let canonical_target = fs::canonicalize(&candidate).map_err(|err| {
        CoreError::backend(
            "owo-artifact file",
            format!("failed to resolve {}: {err}", candidate.display()),
        )
    })?;
    if !canonical_target.starts_with(&canonical_root) {
        return Err(CoreError::backend(
            "owo-artifact security",
            "resolved artifact path escapes authorized directory",
        ));
    }
    let meta = fs::metadata(&canonical_target).map_err(|err| {
        CoreError::backend(
            "owo-artifact file",
            format!("failed to inspect {}: {err}", canonical_target.display()),
        )
    })?;
    if !meta.is_file() {
        return Err(CoreError::backend(
            "owo-artifact file",
            "requested artifact path is not a regular file",
        ));
    }
    let mime = mime_type_for_path(&canonical_target);
    Ok((canonical_target, mime))
}

/// Queries macOS `confstr(_CS_DARWIN_USER_TEMP_DIR)` without trusting `$TMPDIR` or `/tmp`.
#[cfg(target_os = "macos")]
fn darwin_user_temp_dir() -> Option<PathBuf> {
    use std::ffi::{OsStr, c_char, c_int};
    use std::os::unix::ffi::OsStrExt;

    const CS_DARWIN_USER_TEMP_DIR: c_int = 65537;
    unsafe extern "C" {
        fn confstr(name: c_int, buf: *mut c_char, len: usize) -> usize;
    }
    let needed = unsafe { confstr(CS_DARWIN_USER_TEMP_DIR, std::ptr::null_mut(), 0) };
    if needed == 0 || needed > 4096 {
        return None;
    }
    let mut buf = vec![0u8; needed];
    let written = unsafe {
        confstr(
            CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len(),
        )
    };
    if written == 0 || written > buf.len() {
        return None;
    }
    let slice = &buf[..written.saturating_sub(1)];
    if slice.is_empty() {
        return None;
    }
    Some(PathBuf::from(OsStr::from_bytes(slice)))
}

#[cfg(not(target_os = "macos"))]
fn darwin_user_temp_dir() -> Option<PathBuf> {
    None
}

/// Returns `true` when `path` is absolute, fits within `MAX_UNIX_SOCKET_PATH_BYTES` (`103` B),
/// has no `..` or control bytes, and does not live under shared `/tmp` or `/private/tmp`.
fn is_valid_resolved_ui_socket_path(path: &Path) -> bool {
    let Some(raw) = path.to_str() else {
        return false;
    };
    !raw.is_empty()
        && path.is_absolute()
        && raw.len() <= MAX_UNIX_SOCKET_PATH_BYTES
        && !raw.bytes().any(|b| b.is_ascii_control())
        && !path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        && !is_forbidden_system_tmp_path_components(path)
}

/// Resolves `ui.sock` in deterministic `SPEC.md` §2.1 order:
/// 1. `$OWO_RUNTIME_DIR/ui.sock` (when set, non-empty, absolute, and `<= 103` B)
/// 2. `~/Library/Application Support/owo/ui.sock` (when absolute and `<= 103` B)
/// 3. `<confstr(_CS_DARWIN_USER_TEMP_DIR)>/owo/ui.sock` fallback on macOS when `SUN_LEN > 103`
///    (never `/tmp` or `$TMPDIR`).
pub fn default_owo_ui_socket_path() -> Option<PathBuf> {
    let owo_runtime = std::env::var_os("OWO_RUNTIME_DIR").map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let darwin_tmp = darwin_user_temp_dir();
    let xdg_runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    default_owo_ui_socket_path_with(
        owo_runtime.as_deref(),
        home.as_deref(),
        darwin_tmp.as_deref(),
        xdg_runtime.as_deref(),
    )
}

/// Pure injectable helper resolving `ui.sock` per `SPEC.md` §2.1 with `SUN_LEN <= 103` fallback.
pub fn default_owo_ui_socket_path_with(
    owo_runtime_dir: Option<&Path>,
    home_dir: Option<&Path>,
    darwin_user_temp_dir: Option<&Path>,
    xdg_runtime_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(runtime) = owo_runtime_dir.filter(|p| !p.as_os_str().is_empty()) {
        let candidate = runtime.join("ui.sock");
        if is_valid_resolved_ui_socket_path(&candidate) {
            return Some(candidate);
        }
    }

    let default_candidate = {
        #[cfg(target_os = "macos")]
        {
            let _ = xdg_runtime_dir;
            home_dir.map(|home| home.join(OWO_UI_SOCKET_RELATIVE_PATH))
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let Some(runtime) = xdg_runtime_dir.filter(|p| !p.as_os_str().is_empty()) {
                Some(runtime.join("owo").join("ui.sock"))
            } else {
                home_dir.map(|home| home.join(OWO_UI_SOCKET_RELATIVE_PATH))
            }
        }
    };
    if let Some(candidate) = default_candidate
        && is_valid_resolved_ui_socket_path(&candidate)
    {
        return Some(candidate);
    }

    if let Some(tmp_dir) = darwin_user_temp_dir.filter(|p| !p.as_os_str().is_empty()) {
        let fallback = tmp_dir.join("owo").join("ui.sock");
        if is_valid_resolved_ui_socket_path(&fallback) {
            return Some(fallback);
        }
    }

    None
}

/// Pure helper computing the `ui.sock` path from injectable `$HOME` and `$XDG_RUNTIME_DIR` roots.
pub fn default_owo_ui_socket_path_from(
    home_dir: Option<&Path>,
    xdg_runtime_dir: Option<&Path>,
) -> Option<PathBuf> {
    default_owo_ui_socket_path_with(None, home_dir, None, xdg_runtime_dir)
}

/// Resolves the `owo` CLI binary strictly from explicit trusted local paths (NEVER `$PATH`).
pub fn resolve_owo_cli_binary() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    resolve_owo_cli_binary_in(
        home.as_deref(),
        Some(Path::new(TRUSTED_HOMEBREW_OWO_CLI_PATH)),
    )
}

/// Pure injectable helper resolving `owo` strictly from trusted home and Homebrew locations (never `$PATH`).
pub fn resolve_owo_cli_binary_in(
    home_dir: Option<&Path>,
    homebrew_path: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(home) = home_dir.filter(|path| path.is_absolute()) {
        for rel in TRUSTED_HOME_OWO_CLI_PATHS {
            let candidate = home.join(rel);
            if is_executable_regular_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    if let Some(brew_bin) = homebrew_path
        && is_executable_regular_file(brew_bin)
    {
        return Some(brew_bin.to_path_buf());
    }
    None
}

/// Returns `true` when `path` resolves to an existing regular file with an executable bit set on Unix.
fn is_executable_regular_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Returns `true` when `path` targets shared `/tmp` or `/private/tmp` via normalized components
/// (defeats `//tmp/...` and `/private//tmp/...` slash-padding, `RULE-036`).
fn is_forbidden_system_tmp_path_components(path: &Path) -> bool {
    let mut normals = path.components().filter_map(|component| match component {
        Component::Normal(part) => Some(part.to_string_lossy().to_ascii_lowercase()),
        _ => None,
    });
    match normals.next().as_deref() {
        Some("tmp") => true,
        Some("private") => normals.next().as_deref() == Some("tmp"),
        _ => false,
    }
}

/// Returns `true` when `trimmed` targets shared `/tmp` or `/private/tmp` (`RULE-036`).
#[cfg(unix)]
fn is_forbidden_system_tmp_path(trimmed: &str) -> bool {
    is_forbidden_system_tmp_path_components(Path::new(trimmed))
}

/// Verifies `socket_path` (`lstat` non-symlink, Unix socket, owner UID, exact `0600`) and its `0700` non-symlink parent dir.
#[cfg(unix)]
pub fn validate_owo_ui_socket_path_before_connect(socket_path: &Path) -> Result<(), CoreError> {
    let raw = socket_path.to_str().ok_or_else(|| {
        CoreError::backend(
            OWO_UI_SOCKET_SECURITY_CONTEXT,
            "socket path is not valid UTF-8",
        )
    })?;
    if raw.is_empty()
        || raw.len() > MAX_UNIX_SOCKET_PATH_BYTES
        || !socket_path.is_absolute()
        || raw.bytes().any(|b| b.is_ascii_control())
        || socket_path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        || is_forbidden_system_tmp_path(raw.trim_end_matches('/'))
    {
        return Err(CoreError::backend(
            OWO_UI_SOCKET_SECURITY_CONTEXT,
            format!("unsafe socket path `{}`", socket_path.display()),
        ));
    }

    let parent = socket_path.parent().ok_or_else(|| {
        CoreError::backend(
            OWO_UI_SOCKET_SECURITY_CONTEXT,
            "socket path must have a parent directory",
        )
    })?;
    let expected_uid = current_euid();

    let parent_meta = match fs::symlink_metadata(parent) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(CoreError::backend(
                OWO_UI_SOCKET_UNAVAILABLE_CONTEXT,
                format!("socket directory `{}` does not exist", parent.display()),
            ));
        }
        Err(err) => {
            return Err(CoreError::backend(
                "owo-ui socket io",
                format!("inspect socket parent `{}`: {err}", parent.display()),
            ));
        }
    };
    if parent_meta.file_type().is_symlink() || !parent_meta.file_type().is_dir() {
        return Err(CoreError::backend(
            OWO_UI_SOCKET_SECURITY_CONTEXT,
            format!(
                "socket parent `{}` must be a real directory",
                parent.display()
            ),
        ));
    }
    if parent_meta.uid() != expected_uid {
        return Err(CoreError::backend(
            OWO_UI_SOCKET_SECURITY_CONTEXT,
            format!(
                "socket parent `{}` owned by uid {} (expected {expected_uid})",
                parent.display(),
                parent_meta.uid()
            ),
        ));
    }
    let parent_mode = parent_meta.permissions().mode() & 0o777;
    if (parent_mode & GROUP_AND_OTHER_PERMISSION_BITS) != 0 {
        return Err(CoreError::backend(
            OWO_UI_SOCKET_SECURITY_CONTEXT,
            format!(
                "socket parent `{}` mode is 0o{parent_mode:03o} (required 0o700)",
                parent.display()
            ),
        ));
    }
    if let Ok(canonical_parent) = fs::canonicalize(parent)
        && canonical_parent
            .to_str()
            .is_some_and(is_forbidden_system_tmp_path)
    {
        return Err(CoreError::backend(
            OWO_UI_SOCKET_SECURITY_CONTEXT,
            format!("socket parent `{}` resolves inside /tmp", parent.display()),
        ));
    }

    let sock_meta = match fs::symlink_metadata(socket_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(CoreError::backend(
                OWO_UI_SOCKET_UNAVAILABLE_CONTEXT,
                format!("socket `{}` does not exist", socket_path.display()),
            ));
        }
        Err(err) => {
            return Err(CoreError::backend(
                "owo-ui socket io",
                format!("inspect socket `{}`: {err}", socket_path.display()),
            ));
        }
    };
    if sock_meta.file_type().is_symlink() {
        return Err(CoreError::backend(
            OWO_UI_SOCKET_SECURITY_CONTEXT,
            format!("refusing symlink at `{}`", socket_path.display()),
        ));
    }
    if !sock_meta.file_type().is_socket() {
        return Err(CoreError::backend(
            OWO_UI_SOCKET_SECURITY_CONTEXT,
            format!(
                "path `{}` is not a Unix domain socket",
                socket_path.display()
            ),
        ));
    }
    if sock_meta.uid() != expected_uid {
        return Err(CoreError::backend(
            OWO_UI_SOCKET_SECURITY_CONTEXT,
            format!(
                "socket `{}` owned by uid {} (expected {expected_uid})",
                socket_path.display(),
                sock_meta.uid()
            ),
        ));
    }
    let sock_mode = sock_meta.permissions().mode() & POSIX_MODE_MASK;
    if sock_mode != REQUIRED_OWO_UI_SOCKET_MODE {
        return Err(CoreError::backend(
            OWO_UI_SOCKET_SECURITY_CONTEXT,
            format!(
                "socket `{}` mode is 0o{sock_mode:04o} (required 0o0600)",
                socket_path.display()
            ),
        ));
    }
    Ok(())
}

/// Verifies the connected `ui.sock` server peer's effective UID (`getpeereid(3)`),
/// `LOCAL_PEERTOKEN` `audit_token_t`, and `Security.framework` code-signing identity (accepting
/// same-UID peers and macOS `launchd` PID 1 socket activation on the pre-validated `0600` socket).
#[cfg(unix)]
fn verify_owo_ui_peer_euid(stream: &UnixStream) -> Result<(), CoreError> {
    crate::peer_auth::verify_server_peer_credentials(stream)
        .map(|_| ())
        .map_err(|err| CoreError::backend(OWO_UI_SOCKET_SECURITY_CONTEXT, err))
}

/// Validates and frames a bounded HTTP/1.1 `GET` or `POST` request for `owo ui serve-socket`.
pub fn format_owo_ui_http_request(
    surface: OwOUiSurface,
    method: &str,
    target: &str,
    content_type: Option<&str>,
    body: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let normalized_method = method.trim().to_ascii_uppercase();
    if normalized_method != "GET" && normalized_method != "POST" {
        return Err(CoreError::backend(
            "owo-ui request",
            format!("unsupported HTTP method `{method}` (only GET and POST are allowed)"),
        ));
    }
    if target.is_empty()
        || !target.starts_with('/')
        || contains_control_or_backslash(target)
        || target.contains(' ')
    {
        return Err(CoreError::backend(
            "owo-ui request",
            "invalid HTTP request target",
        ));
    }
    if normalized_method == "GET" && !body.is_empty() {
        return Err(CoreError::backend(
            "owo-ui request",
            "GET requests must not include a body",
        ));
    }
    if body.len() > OWO_UI_MAX_POST_BODY_BYTES {
        return Err(CoreError::backend(
            "owo-ui request",
            format!(
                "POST body {} bytes exceeds {OWO_UI_MAX_POST_BODY_BYTES} byte limit",
                body.len()
            ),
        ));
    }

    let mut header = format!(
        "{normalized_method} {target} HTTP/1.1\r\nHost: owo-ui\r\nOrigin: {OWO_UI_SCHEME}://{}\r\nConnection: close\r\n",
        surface.as_str()
    );
    if normalized_method == "POST" {
        let ct = content_type
            .map(str::trim)
            .filter(|val| !val.is_empty() && !contains_control_or_backslash(val))
            .unwrap_or("application/json");
        header.push_str(&format!("Content-Type: {ct}\r\n"));
        header.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    header.push_str("\r\n");

    let mut raw = header.into_bytes();
    raw.extend_from_slice(body);
    Ok(raw)
}

/// Parses a bounded raw HTTP/1.1 response into `OwOUiHttpResponse`, always attaching `OWO_UI_STRICT_CSP`.
pub fn parse_owo_ui_http_response(raw: &[u8]) -> Result<OwOUiHttpResponse, CoreError> {
    let header_end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| {
            CoreError::backend(
                "owo-ui response",
                "malformed HTTP response (missing CRLFCRLF)",
            )
        })?;
    let header_bytes = &raw[..header_end];
    let body_bytes = &raw[header_end + 4..];

    let header_str = std::str::from_utf8(header_bytes).map_err(|_| {
        CoreError::backend(
            "owo-ui response",
            "HTTP response headers are not valid UTF-8",
        )
    })?;
    let mut lines = header_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| CoreError::backend("owo-ui response", "missing HTTP status line"))?;
    let mut status_parts = status_line.split_whitespace();
    let version = status_parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        return Err(CoreError::backend(
            "owo-ui response",
            format!("unsupported HTTP version `{version}`"),
        ));
    }
    let status_token = status_parts
        .next()
        .ok_or_else(|| CoreError::backend("owo-ui response", "missing HTTP status code"))?;
    let status: u16 = status_token.parse().map_err(|_| {
        CoreError::backend(
            "owo-ui response",
            format!("invalid HTTP status code `{status_token}`"),
        )
    })?;
    if !(100..=599).contains(&status) {
        return Err(CoreError::backend(
            "owo-ui response",
            format!("HTTP status code {status} out of range"),
        ));
    }

    let mut content_type: Option<String> = None;
    let mut content_length: Option<usize> = None;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let trimmed_name = name.trim();
        let trimmed_val = value.trim();
        if trimmed_name.eq_ignore_ascii_case("content-type")
            && !trimmed_val.is_empty()
            && !contains_control_or_backslash(trimmed_val)
        {
            content_type = Some(trimmed_val.to_string());
        } else if trimmed_name.eq_ignore_ascii_case("content-length") {
            let parsed_len = trimmed_val.parse::<usize>().map_err(|_| {
                CoreError::backend("owo-ui response", "invalid Content-Length header")
            })?;
            content_length = Some(parsed_len);
        }
    }

    let body = match content_length {
        Some(expected_len) => {
            if expected_len > OWO_UI_MAX_RESPONSE_BYTES {
                return Err(CoreError::backend(
                    "owo-ui response",
                    "response Content-Length exceeds safety cap",
                ));
            }
            if body_bytes.len() < expected_len {
                return Err(CoreError::backend(
                    "owo-ui response",
                    "truncated HTTP response body",
                ));
            }
            body_bytes[..expected_len].to_vec()
        }
        None => body_bytes.to_vec(),
    };

    Ok(OwOUiHttpResponse {
        status,
        content_type: content_type.unwrap_or_else(|| "application/octet-stream".to_string()),
        csp: OWO_UI_STRICT_CSP,
        body,
    })
}

/// Fetches a single HTTP/1.1 `GET` or `POST` resource from `owo ui serve-socket` over a verified `0600` `AF_UNIX` socket.
pub fn fetch_owo_ui_unix_socket(
    socket_path: &Path,
    surface: OwOUiSurface,
    method: &str,
    target: &str,
    content_type: Option<&str>,
    body: &[u8],
) -> Result<OwOUiHttpResponse, CoreError> {
    let request_bytes = format_owo_ui_http_request(surface, method, target, content_type, body)?;

    #[cfg(not(unix))]
    {
        let _ = (socket_path, request_bytes);
        return Err(CoreError::backend(
            OWO_UI_SOCKET_UNAVAILABLE_CONTEXT,
            "Unix domain sockets are unsupported on this platform",
        ));
    }

    #[cfg(unix)]
    {
        validate_owo_ui_socket_path_before_connect(socket_path)?;

        let mut stream = match UnixStream::connect(socket_path) {
            Ok(stream) => stream,
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                ) =>
            {
                return Err(CoreError::backend(
                    OWO_UI_SOCKET_UNAVAILABLE_CONTEXT,
                    format!(
                        "owo ui serve-socket not listening at {}",
                        socket_path.display()
                    ),
                ));
            }
            Err(err) => {
                return Err(CoreError::backend(
                    "owo-ui socket io",
                    format!("connect {}: {err}", socket_path.display()),
                ));
            }
        };

        let timeout = Duration::from_millis(OWO_UI_SOCKET_IO_TIMEOUT_MS);
        let deadline = Instant::now() + timeout;
        stream.set_read_timeout(Some(timeout)).map_err(|err| {
            CoreError::backend("owo-ui socket io", format!("set read timeout: {err}"))
        })?;
        stream.set_write_timeout(Some(timeout)).map_err(|err| {
            CoreError::backend("owo-ui socket io", format!("set write timeout: {err}"))
        })?;

        verify_owo_ui_peer_euid(&stream)?;

        stream.write_all(&request_bytes).map_err(|err| {
            CoreError::backend("owo-ui socket io", format!("write request: {err}"))
        })?;
        stream.flush().map_err(|err| {
            CoreError::backend("owo-ui socket io", format!("flush request: {err}"))
        })?;
        let _ = stream.shutdown(Shutdown::Write);

        let mut raw_response = Vec::new();
        let mut chunk = [0u8; OWO_UI_READ_CHUNK_BYTES];
        loop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(CoreError::backend(
                    "owo-ui socket io",
                    "owo ui socket request timed out",
                ));
            };
            if remaining.is_zero() {
                return Err(CoreError::backend(
                    "owo-ui socket io",
                    "owo ui socket request timed out",
                ));
            }
            let _ = stream.set_read_timeout(Some(remaining.max(Duration::from_millis(1))));
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let Some(next_len) = raw_response.len().checked_add(n) else {
                        return Err(CoreError::backend(
                            "owo-ui response",
                            "response size overflow",
                        ));
                    };
                    if next_len > OWO_UI_MAX_RESPONSE_BYTES {
                        return Err(CoreError::backend(
                            "owo-ui response",
                            format!(
                                "response exceeded {OWO_UI_MAX_RESPONSE_BYTES} byte safety cap"
                            ),
                        ));
                    }
                    raw_response.extend_from_slice(&chunk[..n]);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    return Err(CoreError::backend(
                        "owo-ui socket io",
                        format!("read response: {err}"),
                    ));
                }
            }
        }

        parse_owo_ui_http_response(&raw_response)
    }
}

/// Escapes HTML text characters (`&`, `<`, `>`, `"`, `'`) to keep offline fallback markup strictly safe.
fn escape_html_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() && !matches!(c, '\n' | '\t') => continue,
            c => out.push(c),
        }
    }
    out
}

/// Renders a theme-matched offline HTML fallback document with zero external URLs and zero inline scripts.
pub fn render_owo_ui_offline_fallback_html(
    surface: OwOUiSurface,
    theme: ThemeColors,
    reason: &str,
) -> String {
    let bg_window = format_hex_rgb_color(theme.bg_window);
    let bg_surface = format_hex_rgb_color(theme.bg_surface);
    let border_subtle = format_hex_rgb_color(theme.border_subtle);
    let accent = format_hex_rgb_color(theme.accent_primary);
    let text_primary = format_hex_rgb_color(theme.text_primary);
    let text_secondary = format_hex_rgb_color(theme.text_secondary);
    let text_muted = format_hex_rgb_color(theme.text_muted);

    let title = escape_html_text(surface.label());
    let uri = escape_html_text(&surface.uri());
    let escaped_reason = escape_html_text(reason.trim());
    let slug = surface.as_str();

    format!(
        "<!DOCTYPE html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<title>{title} — OwO Mux</title>\n\
<style>\n\
:root {{ color-scheme: dark light; }}\n\
* {{ box-sizing: border-box; }}\n\
html, body {{ margin: 0; padding: 0; width: 100%; height: 100%; background: {bg_window}; color: {text_primary}; font-family: -apple-system, BlinkMacSystemFont, \"SF Pro Text\", sans-serif; }}\n\
main {{ min-height: 100%; display: flex; align-items: center; justify-content: center; padding: 32px; }}\n\
.card {{ max-width: 520px; width: 100%; background: {bg_surface}; border: 1px solid {border_subtle}; border-radius: 10px; padding: 24px 28px; }}\n\
.eyebrow {{ font-size: 11px; letter-spacing: 0.08em; text-transform: uppercase; color: {accent}; margin-bottom: 8px; font-weight: 600; }}\n\
h1 {{ margin: 0 0 8px 0; font-size: 18px; font-weight: 600; color: {text_primary}; }}\n\
p {{ margin: 0 0 12px 0; font-size: 13px; line-height: 1.5; color: {text_secondary}; }}\n\
.reason {{ font-size: 12px; color: {text_muted}; padding: 10px 12px; background: {bg_window}; border: 1px solid {border_subtle}; border-radius: 6px; margin-bottom: 14px; word-break: break-word; }}\n\
code {{ font-family: var(--owo-font-mono, '0xProto', ui-monospace, \"SF Mono\", Menlo, monospace); font-size: 12px; color: {text_primary}; }}\n\
.hint {{ font-size: 12px; color: {text_muted}; margin-bottom: 0; }}\n\
</style>\n\
</head>\n\
<body>\n\
<main>\n\
<section class=\"card\">\n\
<div class=\"eyebrow\">OwO Local Surface · {uri}</div>\n\
<h1>{title} is offline</h1>\n\
<p>OwO Mux connects to <code>owo ui serve-socket</code> strictly over a local <code>0600</code> Unix socket with zero TCP ports and zero network access.</p>\n\
<div class=\"reason\">{escaped_reason}</div>\n\
<p class=\"hint\">Start the local UI server with <code>owo ui serve-socket</code> (or run <code>owo ui {slug}</code>) and click Reload.</p>\n\
</section>\n\
</main>\n\
</body>\n\
</html>\n"
    )
}

/// Validated Kanban surface action decoded from [`BuiltInWebViewMessage::Action`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KanbanWebViewAction {
    /// Toggles between `CurrentRepo` and `AllWatchedRepos` scope.
    ToggleRepoScope,
    /// Triggers a manual Tickets sync / retry.
    Refresh,
    /// Selects a Ticket card to display in the inline/slide-over Ticket Detail view.
    SelectTicket {
        /// Canonical Ticket identifier (`owner/repo#number`).
        ticket_id: TicketId,
    },
    /// Closes the inline/slide-over Ticket Detail view while staying on the Kanban board.
    CloseDetail,
    /// Opens the Dispatch launcher (or focuses the linked Session) for `ticket_id`.
    DispatchTicket {
        /// Canonical Ticket identifier (`owner/repo#number`).
        ticket_id: TicketId,
    },
    /// Opens a validated `http://` or `https://` URL externally in the default browser.
    OpenExternalUrl {
        /// Validated external URL.
        url: String,
    },
}

impl KanbanWebViewAction {
    /// Parses and validates a Kanban [`BuiltInWebViewMessage::Action`] `(name, payload)` pair.
    pub fn from_built_in_action(name: &str, payload: &JsonValue) -> Result<Self, CoreError> {
        let parse_ticket_id = || -> Result<TicketId, CoreError> {
            let raw = payload
                .as_object()
                .and_then(|obj| obj.get("ticket_id"))
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CoreError::InvalidConfig {
                    key: "ipc.payload.ticket_id".into(),
                    message: format!(
                        "kanban action `{name}` requires non-empty string `payload.ticket_id`"
                    ),
                })?;
            Ok(TicketId::new(raw))
        };
        match name {
            "toggle_repo_scope" => Ok(Self::ToggleRepoScope),
            "refresh" => Ok(Self::Refresh),
            "select_ticket" => Ok(Self::SelectTicket {
                ticket_id: parse_ticket_id()?,
            }),
            "close_detail" => Ok(Self::CloseDetail),
            "dispatch_ticket" => Ok(Self::DispatchTicket {
                ticket_id: parse_ticket_id()?,
            }),
            "open_external_url" => {
                let raw_url = payload
                    .as_object()
                    .and_then(|obj| obj.get("url"))
                    .and_then(JsonValue::as_str)
                    .map(str::trim)
                    .ok_or_else(|| CoreError::InvalidConfig {
                        key: "ipc.payload.url".into(),
                        message: "kanban action `open_external_url` requires string `payload.url`"
                            .into(),
                    })?;
                if !is_safe_openable_url(raw_url) {
                    return Err(CoreError::InvalidConfig {
                        key: "ipc.payload.url".into(),
                        message: format!(
                            "unsafe external URL `{}` (only http:// and https:// are allowed)",
                            raw_url.escape_default()
                        ),
                    });
                }
                Ok(Self::OpenExternalUrl {
                    url: raw_url.to_string(),
                })
            }
            other => Err(CoreError::InvalidConfig {
                key: "ipc.name".into(),
                message: format!("unknown kanban webview action `{}`", other.escape_default()),
            }),
        }
    }
}

/// Pure inputs required to project live Kanban board + Ticket Detail state into JSON for `owo-mux://kanban`.
pub struct KanbanSnapshotInput<'a> {
    /// Active theme preset slug.
    pub theme: &'a str,
    /// Projected 4-column Kanban board cards.
    pub columns: &'a KanbanBoardColumns,
    /// Full set of fetched open Ticket records (for resolving selected Ticket detail).
    pub records: &'a [TicketRecord],
    /// Live Sessions (for linked Session titles, hosts, and statuses).
    pub sessions: &'a [Session],
    /// Map of linked `TicketId` -> `SessionId`.
    pub linked_sessions: &'a HashMap<TicketId, SessionId>,
    /// Active Tickets scope filter.
    pub filter: TicketFilter,
    /// Active Session's resolved repository, if any.
    pub current_repo: Option<&'a RepoSlug>,
    /// Total count of deduplicated watched repositories.
    pub watched_repo_count: usize,
    /// Projected sync status bar view.
    pub status_bar: &'a TicketsStatusBarView,
    /// Whether a Tickets refresh/discovery task is currently in flight.
    pub loading: bool,
    /// Latest transient sync error message, if any.
    pub status_error: Option<&'a str>,
    /// Persistent config parse error message, if any.
    pub config_error: Option<&'a str>,
    /// Transient inline dispatch notice, if any.
    pub dispatch_notice: Option<&'a str>,
    /// Currently selected Ticket identifier for the inline/slide-over detail drawer, if any.
    pub selected_ticket_id: Option<&'a TicketId>,
}

fn serialize_linked_session_json(
    session_id: SessionId,
    sessions_by_id: &HashMap<SessionId, &Session>,
) -> JsonValue {
    let mut map = BTreeMap::new();
    map.insert("id".into(), session_id_to_json(session_id));
    if let Some(session) = sessions_by_id.get(&session_id) {
        map.insert("title".into(), JsonValue::String(session.title.clone()));
        map.insert(
            "host_id".into(),
            JsonValue::String(session.host_id.as_str().to_string()),
        );
        map.insert(
            "status".into(),
            JsonValue::String(session.status.as_str().to_string()),
        );
    } else {
        map.insert("title".into(), JsonValue::String(format!("Session #{session_id}")));
        map.insert("host_id".into(), JsonValue::String(String::new()));
        map.insert("status".into(), JsonValue::String("idle".into()));
    }
    JsonValue::Object(map)
}

fn serialize_ticket_base_fields(
    record: &TicketRecord,
    linked_session_id: Option<SessionId>,
    open_blocker_numbers: &[u64],
    active_blocker_count: u32,
    sessions_by_id: &HashMap<SessionId, &Session>,
) -> BTreeMap<String, JsonValue> {
    let mut map = BTreeMap::new();
    map.insert("id".into(), JsonValue::String(record.id.as_str().to_string()));
    map.insert(
        "repository".into(),
        JsonValue::String(record.repository.to_string()),
    );
    map.insert(
        "number".into(),
        JsonValue::Integer(i64::try_from(record.number).unwrap_or(i64::MAX)),
    );
    map.insert("title".into(), JsonValue::String(record.display_title()));
    map.insert(
        "url".into(),
        if is_safe_openable_url(&record.url) {
            JsonValue::String(record.url.clone())
        } else {
            JsonValue::Null
        },
    );
    map.insert(
        "labels".into(),
        JsonValue::Array(
            record
                .labels
                .iter()
                .map(|label| JsonValue::String(label.clone()))
                .collect(),
        ),
    );
    map.insert(
        "assignees".into(),
        JsonValue::Array(
            record
                .assignees
                .iter()
                .map(|assignee| JsonValue::String(assignee.clone()))
                .collect(),
        ),
    );
    map.insert(
        "author".into(),
        record
            .author
            .as_ref()
            .map_or(JsonValue::Null, |a| JsonValue::String(a.clone())),
    );
    map.insert(
        "comment_count".into(),
        JsonValue::Integer(i64::from(record.comment_count)),
    );
    map.insert(
        "updated_at".into(),
        record
            .updated_at
            .as_ref()
            .map_or(JsonValue::Null, |ts| JsonValue::String(ts.clone())),
    );
    map.insert(
        "open_blocker_numbers".into(),
        JsonValue::Array(
            open_blocker_numbers
                .iter()
                .map(|n| JsonValue::Integer(i64::try_from(*n).unwrap_or(i64::MAX)))
                .collect(),
        ),
    );
    map.insert(
        "active_blocker_count".into(),
        JsonValue::Integer(i64::from(active_blocker_count)),
    );
    map.insert(
        "parent_number".into(),
        record.parent_number.map_or(JsonValue::Null, |n| {
            JsonValue::Integer(i64::try_from(n).unwrap_or(i64::MAX))
        }),
    );
    map.insert(
        "sub_issue_completed".into(),
        JsonValue::Integer(i64::from(record.sub_issue_completed)),
    );
    map.insert(
        "sub_issue_total".into(),
        JsonValue::Integer(i64::from(record.sub_issue_total)),
    );
    map.insert(
        "runbook".into(),
        match record.runbook_step_progress() {
            Some(progress) => {
                let mut rb = BTreeMap::new();
                rb.insert(
                    "step_number".into(),
                    JsonValue::Integer(i64::from(progress.step_number)),
                );
                rb.insert(
                    "total_steps".into(),
                    progress
                        .total_steps
                        .map_or(JsonValue::Null, |t| JsonValue::Integer(i64::from(t))),
                );
                rb.insert("step_name".into(), JsonValue::String(progress.step_name.clone()));
                rb.insert("pill_label".into(), JsonValue::String(progress.pill_label()));
                rb.insert(
                    "progress_percent".into(),
                    progress.progress_fraction().map_or(JsonValue::Null, |f| {
                        JsonValue::Integer((f * 100.0).round() as i64)
                    }),
                );
                JsonValue::Object(rb)
            }
            None => JsonValue::Null,
        },
    );
    map.insert(
        "linked_session".into(),
        linked_session_id.map_or(JsonValue::Null, |sid| {
            serialize_linked_session_json(sid, sessions_by_id)
        }),
    );
    map
}

fn serialize_kanban_card(
    card: &KanbanTicket,
    sessions_by_id: &HashMap<SessionId, &Session>,
) -> JsonValue {
    JsonValue::Object(serialize_ticket_base_fields(
        &card.grouped.record,
        card.grouped.linked_session_id,
        &card.open_blocker_numbers,
        card.grouped.active_blocker_count,
        sessions_by_id,
    ))
}

/// Projects live Kanban board columns, sync status, repo scope, and optional selected Ticket detail into JSON for `owo-mux://kanban`.
pub fn build_kanban_webview_snapshot(input: &KanbanSnapshotInput<'_>) -> JsonValue {
    let sessions_by_id: HashMap<SessionId, &Session> =
        input.sessions.iter().map(|s| (s.id, s)).collect();

    let mut columns_map = BTreeMap::new();
    columns_map.insert(
        "frontier".into(),
        JsonValue::Array(
            input
                .columns
                .frontier
                .iter()
                .map(|c| serialize_kanban_card(c, &sessions_by_id))
                .collect(),
        ),
    );
    columns_map.insert(
        "active".into(),
        JsonValue::Array(
            input
                .columns
                .active
                .iter()
                .map(|c| serialize_kanban_card(c, &sessions_by_id))
                .collect(),
        ),
    );
    columns_map.insert(
        "needs_human".into(),
        JsonValue::Array(
            input
                .columns
                .needs_human
                .iter()
                .map(|c| serialize_kanban_card(c, &sessions_by_id))
                .collect(),
        ),
    );
    columns_map.insert(
        "blocked".into(),
        JsonValue::Array(
            input
                .columns
                .blocked
                .iter()
                .map(|c| serialize_kanban_card(c, &sessions_by_id))
                .collect(),
        ),
    );

    let mut sync_map = BTreeMap::new();
    let tone_str = match input.status_bar.tone {
        TicketsStatusTone::Syncing => "syncing",
        TicketsStatusTone::Healthy => "healthy",
        TicketsStatusTone::Idle => "idle",
        TicketsStatusTone::Error(_) => "error",
    };
    sync_map.insert("tone".into(), JsonValue::String(tone_str.into()));
    sync_map.insert(
        "label".into(),
        JsonValue::String(input.status_bar.label.clone()),
    );
    sync_map.insert("loading".into(), JsonValue::Bool(input.loading));
    sync_map.insert(
        "show_retry".into(),
        JsonValue::Bool(input.status_bar.show_retry),
    );
    sync_map.insert(
        "status_error".into(),
        input
            .status_error
            .map_or(JsonValue::Null, |e| JsonValue::String(e.to_string())),
    );
    sync_map.insert(
        "config_error".into(),
        input
            .config_error
            .map_or(JsonValue::Null, |e| JsonValue::String(e.to_string())),
    );
    sync_map.insert(
        "dispatch_notice".into(),
        input
            .dispatch_notice
            .map_or(JsonValue::Null, |n| JsonValue::String(n.to_string())),
    );

    let selected_ticket = input.selected_ticket_id.and_then(|selected_id| {
        let record = input.records.iter().find(|r| &r.id == selected_id)?;
        let linked_session_id = input.linked_sessions.get(&record.id).copied();
        let all_cards = input
            .columns
            .frontier
            .iter()
            .chain(input.columns.active.iter())
            .chain(input.columns.needs_human.iter())
            .chain(input.columns.blocked.iter());
        let matched_card = all_cards.into_iter().find(|c| c.grouped.record.id == record.id);
        let open_blockers: Vec<u64> = matched_card
            .map(|c| c.open_blocker_numbers.clone())
            .unwrap_or_else(|| record.blocked_by_numbers.clone());
        let active_blocker_count = matched_card
            .map(|c| c.grouped.active_blocker_count)
            .unwrap_or(record.open_blocker_count);
        let mut detail = serialize_ticket_base_fields(
            record,
            linked_session_id,
            &open_blockers,
            active_blocker_count,
            &sessions_by_id,
        );
        detail.insert("body".into(), JsonValue::String(record.body.clone()));
        detail.insert(
            "runbook_steps".into(),
            match project_runbook_progress_popover(record) {
                Some(popover) => JsonValue::Array(
                    popover
                        .steps
                        .into_iter()
                        .map(|step| {
                            let mut s = BTreeMap::new();
                            s.insert(
                                "step_number".into(),
                                JsonValue::Integer(i64::from(step.step_number)),
                            );
                            s.insert("label".into(), JsonValue::String(step.label));
                            let status = match step.status {
                                RunbookStepStatus::Completed => "completed",
                                RunbookStepStatus::Current => "current",
                                RunbookStepStatus::Remaining => "remaining",
                                RunbookStepStatus::Skipped => "skipped",
                            };
                            s.insert("status".into(), JsonValue::String(status.into()));
                            JsonValue::Object(s)
                        })
                        .collect(),
                ),
                None => JsonValue::Array(Vec::new()),
            },
        );
        Some(JsonValue::Object(detail))
    });

    let scope = if input.filter == TicketFilter::CurrentRepo {
        "current_repo"
    } else {
        "all_watched_repos"
    };

    let mut root = BTreeMap::new();
    root.insert("surface".into(), MuxBuiltInSurface::Kanban.to_json());
    root.insert("theme".into(), JsonValue::String(input.theme.to_string()));
    root.insert("scope".into(), JsonValue::String(scope.into()));
    root.insert(
        "current_repo".into(),
        input
            .current_repo
            .map_or(JsonValue::Null, |r| JsonValue::String(r.to_string())),
    );
    root.insert(
        "watched_repo_count".into(),
        JsonValue::Integer(i64::try_from(input.watched_repo_count).unwrap_or(i64::MAX)),
    );
    root.insert("sync".into(), JsonValue::Object(sync_map));
    root.insert("columns".into(), JsonValue::Object(columns_map));
    let selected_ticket_id = selected_ticket
        .as_ref()
        .and(input.selected_ticket_id)
        .map_or(JsonValue::Null, |id| {
            JsonValue::String(id.as_str().to_string())
        });
    root.insert("selected_ticket_id".into(), selected_ticket_id);
    root.insert(
        "selected_ticket".into(),
        selected_ticket.unwrap_or(JsonValue::Null),
    );
    JsonValue::Object(root)
}

/// Maximum number of top RSS process rows projected into the System Monitor WebView snapshot.
const MAX_SYSTEM_MONITOR_PROCESS_ROWS: usize = 10;
/// Maximum number of mounted storage volumes projected into the System Monitor WebView snapshot.
const MAX_SYSTEM_MONITOR_STORAGE_VOLUMES: usize = 8;
/// Visual amplification factor applied to per-process RSS percentage bars (matching `system-tui`'s `p * 3.0`).
const SYSTEM_MONITOR_PROCESS_BAR_SCALE_FACTOR: f32 = 3.0;
/// Seconds per minute used to convert stale usage cache age into whole minutes.
const SYSTEM_MONITOR_SECS_PER_MINUTE: i64 = 60;

/// Validated System Monitor surface action decoded from [`BuiltInWebViewMessage::Action`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemMonitorWebViewAction {
    /// Selects `host_id` to inspect and poll live metrics.
    SelectHost {
        /// Registered Host identifier.
        host_id: HostId,
    },
    /// Triggers an immediate manual metrics refresh.
    Refresh,
    /// Toggles Keep Alive ("caffeine") sleep prevention.
    ToggleKeepAlive,
}

impl SystemMonitorWebViewAction {
    /// Parses and validates a System Monitor [`BuiltInWebViewMessage::Action`] `(name, payload)` pair.
    pub fn from_built_in_action(name: &str, payload: &JsonValue) -> Result<Self, CoreError> {
        match name {
            "select_host" => {
                let raw = payload
                    .as_object()
                    .and_then(|obj| obj.get("host_id"))
                    .and_then(JsonValue::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| CoreError::InvalidConfig {
                        key: "ipc.payload.host_id".into(),
                        message: "system-monitor action `select_host` requires non-empty string `payload.host_id`"
                            .into(),
                    })?;
                Ok(Self::SelectHost {
                    host_id: HostId::new(raw),
                })
            }
            "refresh" => Ok(Self::Refresh),
            "toggle_keep_alive" => Ok(Self::ToggleKeepAlive),
            other => Err(CoreError::InvalidConfig {
                key: "ipc.name".into(),
                message: format!(
                    "unknown system-monitor webview action `{}`",
                    other.escape_default()
                ),
            }),
        }
    }
}

/// Host entry displayed in the `owo-mux://system-monitor` Host selector bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemMonitorHostSummary {
    /// Stable registered Host identifier.
    pub id: HostId,
    /// Human-readable Host display label.
    pub label: String,
    /// Live transport connection status for the Host dot indicator.
    pub connection_status: HostConnectionStatus,
}

/// Pure inputs required to project live multi-Host telemetry, Keep Alive, and Host Sessions into JSON for `owo-mux://system-monitor`.
pub struct SystemMonitorSnapshotInput<'a> {
    /// Active theme preset slug.
    pub theme: &'a str,
    /// Currently selected Host ID.
    pub selected_host_id: &'a HostId,
    /// Ordered list of registered Hosts (local + remote SSH).
    pub hosts: &'a [SystemMonitorHostSummary],
    /// Latest collected metrics snapshot for `selected_host_id`, if any.
    pub snapshot: Option<&'a SystemMetricsSnapshot>,
    /// Latest collection error message for `selected_host_id`, if any.
    pub error: Option<&'a str>,
    /// `true` while an initial or switched-Host poll is in flight.
    pub loading: bool,
    /// Live Keep Alive status summary.
    pub keep_alive_summary: &'a KeepAliveSummary,
    /// Elapsed seconds since the active Keep Alive assertion was acquired, or `None` when disabled.
    pub keep_alive_awake_secs: Option<u64>,
    /// Live Sessions across all Hosts (filtered to `selected_host_id` for the Host Sessions card).
    pub sessions: &'a [Session],
}

const fn load_level_slug(level: LoadLevel) -> &'static str {
    match level {
        LoadLevel::Normal => "normal",
        LoadLevel::Elevated => "elevated",
        LoadLevel::Critical => "critical",
    }
}

const fn host_connection_status_slug(status: &HostConnectionStatus) -> &'static str {
    match status {
        HostConnectionStatus::Local => "local",
        HostConnectionStatus::Connected => "connected",
        HostConnectionStatus::Connecting => "connecting",
        HostConnectionStatus::Reconnecting { .. } => "reconnecting",
        HostConnectionStatus::Disconnected => "disconnected",
    }
}

fn sanitize_percent(value: f32) -> f64 {
    if value.is_finite() {
        f64::from(value.clamp(0.0, 100.0))
    } else {
        0.0
    }
}

fn serialize_system_metrics_json(snapshot: &SystemMetricsSnapshot) -> JsonValue {
    let mut cpu_map = BTreeMap::new();
    cpu_map.insert(
        "global_percent".into(),
        JsonValue::Float(sanitize_percent(snapshot.cpu.global_percent)),
    );
    cpu_map.insert(
        "global_level".into(),
        JsonValue::String(load_level_slug(classify_load_level(snapshot.cpu.global_percent)).into()),
    );
    cpu_map.insert(
        "core_count".into(),
        JsonValue::Integer(i64::try_from(snapshot.cpu.per_core_percent.len()).unwrap_or(i64::MAX)),
    );
    cpu_map.insert(
        "per_core".into(),
        JsonValue::Array(
            snapshot
                .cpu
                .per_core_percent
                .iter()
                .copied()
                .enumerate()
                .map(|(idx, pct)| {
                    let mut core = BTreeMap::new();
                    core.insert(
                        "index".into(),
                        JsonValue::Integer(i64::try_from(idx).unwrap_or(i64::MAX)),
                    );
                    core.insert("percent".into(), JsonValue::Float(sanitize_percent(pct)));
                    core.insert(
                        "level".into(),
                        JsonValue::String(load_level_slug(classify_load_level(pct)).into()),
                    );
                    JsonValue::Object(core)
                })
                .collect(),
        ),
    );

    let mem = &snapshot.memory;
    let ram_pct = mem.ram_percent();
    let swap_pct = mem.swap_percent();
    let mut mem_map = BTreeMap::new();
    mem_map.insert(
        "ram_used_label".into(),
        JsonValue::String(format_bytes(mem.ram_used_bytes)),
    );
    mem_map.insert(
        "ram_total_label".into(),
        JsonValue::String(format_bytes(mem.ram_total_bytes)),
    );
    mem_map.insert("ram_percent".into(), JsonValue::Float(sanitize_percent(ram_pct)));
    mem_map.insert(
        "ram_level".into(),
        JsonValue::String(load_level_slug(classify_load_level(ram_pct)).into()),
    );
    mem_map.insert(
        "swap_used_label".into(),
        JsonValue::String(format_bytes(mem.swap_used_bytes)),
    );
    mem_map.insert(
        "swap_total_label".into(),
        JsonValue::String(format_bytes(mem.swap_total_bytes)),
    );
    mem_map.insert(
        "swap_percent".into(),
        JsonValue::Float(sanitize_percent(swap_pct)),
    );
    mem_map.insert(
        "swap_level".into(),
        JsonValue::String(load_level_slug(classify_load_level(swap_pct)).into()),
    );

    let total_ram = mem.ram_total_bytes;
    let top_processes = JsonValue::Array(
        snapshot
            .top_processes
            .iter()
            .take(MAX_SYSTEM_MONITOR_PROCESS_ROWS)
            .map(|entry| {
                let pct = usage_percent(entry.rss_bytes, total_ram);
                let scaled = (pct * SYSTEM_MONITOR_PROCESS_BAR_SCALE_FACTOR).min(100.0);
                let mut row = BTreeMap::new();
                row.insert("name".into(), JsonValue::String(entry.name.clone()));
                row.insert(
                    "rss_label".into(),
                    JsonValue::String(format_bytes(entry.rss_bytes)),
                );
                row.insert("percent".into(), JsonValue::Float(sanitize_percent(pct)));
                row.insert(
                    "bar_percent".into(),
                    JsonValue::Float(sanitize_percent(scaled)),
                );
                row.insert(
                    "level".into(),
                    JsonValue::String(load_level_slug(classify_load_level(scaled)).into()),
                );
                JsonValue::Object(row)
            })
            .collect(),
    );

    let storage = JsonValue::Array(
        snapshot
            .storage
            .iter()
            .take(MAX_SYSTEM_MONITOR_STORAGE_VOLUMES)
            .map(|volume| {
                let pct = volume.used_percent();
                let mut row = BTreeMap::new();
                row.insert(
                    "mount_point".into(),
                    JsonValue::String(volume.mount_point.clone()),
                );
                row.insert(
                    "used_label".into(),
                    JsonValue::String(format_bytes(volume.used_bytes)),
                );
                row.insert(
                    "total_label".into(),
                    JsonValue::String(format_bytes(volume.total_bytes)),
                );
                row.insert("used_percent".into(), JsonValue::Float(sanitize_percent(pct)));
                row.insert(
                    "level".into(),
                    JsonValue::String(load_level_slug(classify_load_level(pct)).into()),
                );
                JsonValue::Object(row)
            })
            .collect(),
    );

    let mut usage_map = BTreeMap::new();
    match &snapshot.agent_usage {
        UsageCacheState::Missing => {
            usage_map.insert("state".into(), JsonValue::String("missing".into()));
        }
        UsageCacheState::Unreadable => {
            usage_map.insert("state".into(), JsonValue::String("unreadable".into()));
        }
        UsageCacheState::Available(usage) => {
            let stale = usage.is_stale(snapshot.collected_at_epoch_secs);
            let stale_mins = usage.age_secs(snapshot.collected_at_epoch_secs)
                / SYSTEM_MONITOR_SECS_PER_MINUTE;
            let mood = usage.pace_mood();
            usage_map.insert("state".into(), JsonValue::String("available".into()));
            usage_map.insert("stale".into(), JsonValue::Bool(stale));
            usage_map.insert("stale_mins".into(), JsonValue::Integer(stale_mins.max(0)));
            usage_map.insert(
                "five_hour_percent".into(),
                JsonValue::Float(sanitize_percent(usage.five_hour_percent)),
            );
            usage_map.insert(
                "five_hour_level".into(),
                JsonValue::String(
                    load_level_slug(classify_load_level(usage.five_hour_percent)).into(),
                ),
            );
            usage_map.insert(
                "five_hour_reset".into(),
                JsonValue::String(usage.five_hour_reset.clone()),
            );
            usage_map.insert(
                "seven_day_percent".into(),
                JsonValue::Float(sanitize_percent(usage.seven_day_percent)),
            );
            usage_map.insert(
                "seven_day_level".into(),
                JsonValue::String(
                    load_level_slug(classify_load_level(usage.seven_day_percent)).into(),
                ),
            );
            usage_map.insert(
                "seven_day_reset".into(),
                JsonValue::String(usage.seven_day_reset.clone()),
            );
            usage_map.insert(
                "pace_percent".into(),
                JsonValue::Integer(i64::from(usage.pace_percent)),
            );
            usage_map.insert(
                "pace_mood_label".into(),
                JsonValue::String(mood.label().into()),
            );
            usage_map.insert(
                "pace_level".into(),
                JsonValue::String(load_level_slug(mood.load_level()).into()),
            );
        }
    }

    let mut map = BTreeMap::new();
    map.insert("cpu".into(), JsonValue::Object(cpu_map));
    map.insert("memory".into(), JsonValue::Object(mem_map));
    map.insert("top_processes".into(), top_processes);
    map.insert("storage".into(), storage);
    map.insert("agent_usage".into(), JsonValue::Object(usage_map));
    JsonValue::Object(map)
}

/// Projects live multi-Host system metrics, Keep Alive status, and per-Host Sessions into JSON for `owo-mux://system-monitor`.
pub fn build_system_monitor_webview_snapshot(input: &SystemMonitorSnapshotInput<'_>) -> JsonValue {
    let hosts = JsonValue::Array(
        input
            .hosts
            .iter()
            .map(|host| {
                let session_count = input
                    .sessions
                    .iter()
                    .filter(|s| {
                        s.host_id == host.id
                            && s.built_in_webview != Some(MuxBuiltInSurface::SystemMonitor)
                    })
                    .count();
                let mut item = BTreeMap::new();
                item.insert("id".into(), JsonValue::String(host.id.as_str().to_string()));
                item.insert("label".into(), JsonValue::String(host.label.clone()));
                item.insert(
                    "status".into(),
                    JsonValue::String(host_connection_status_slug(&host.connection_status).into()),
                );
                item.insert(
                    "selected".into(),
                    JsonValue::Bool(&host.id == input.selected_host_id),
                );
                item.insert(
                    "session_count".into(),
                    JsonValue::Integer(i64::try_from(session_count).unwrap_or(i64::MAX)),
                );
                JsonValue::Object(item)
            })
            .collect(),
    );

    let keep_alive_badge = if input.keep_alive_summary.enabled {
        format!(
            "\u{2615} awake {}",
            format_duration_compact(input.keep_alive_awake_secs.unwrap_or(0))
        )
    } else {
        "Keep Alive: Off".to_string()
    };
    let mut keep_alive_map = BTreeMap::new();
    keep_alive_map.insert(
        "enabled".into(),
        JsonValue::Bool(input.keep_alive_summary.enabled),
    );
    keep_alive_map.insert(
        "headline".into(),
        JsonValue::String(input.keep_alive_summary.headline.into()),
    );
    keep_alive_map.insert("badge".into(), JsonValue::String(keep_alive_badge));

    let host_sessions = JsonValue::Array(
        input
            .sessions
            .iter()
            .filter(|s| {
                &s.host_id == input.selected_host_id
                    && s.built_in_webview != Some(MuxBuiltInSurface::SystemMonitor)
            })
            .map(|session| {
                let mut item = BTreeMap::new();
                item.insert("id".into(), session_id_to_json(session.id));
                item.insert("title".into(), JsonValue::String(session.title.clone()));
                item.insert(
                    "status".into(),
                    JsonValue::String(session.status.as_str().to_string()),
                );
                item.insert(
                    "working_directory".into(),
                    session
                        .working_directory
                        .as_ref()
                        .map_or(JsonValue::Null, |dir| JsonValue::String(dir.clone())),
                );
                JsonValue::Object(item)
            })
            .collect(),
    );

    let mut root = BTreeMap::new();
    root.insert("surface".into(), MuxBuiltInSurface::SystemMonitor.to_json());
    root.insert("theme".into(), JsonValue::String(input.theme.to_string()));
    root.insert(
        "selected_host_id".into(),
        JsonValue::String(input.selected_host_id.as_str().to_string()),
    );
    root.insert("loading".into(), JsonValue::Bool(input.loading));
    root.insert(
        "error".into(),
        input
            .error
            .map_or(JsonValue::Null, |e| JsonValue::String(e.to_string())),
    );
    root.insert("hosts".into(), hosts);
    root.insert("keep_alive".into(), JsonValue::Object(keep_alive_map));
    root.insert(
        "metrics".into(),
        input
            .snapshot
            .map_or(JsonValue::Null, serialize_system_metrics_json),
    );
    root.insert("sessions".into(), host_sessions);
    JsonValue::Object(root)
}

/// Formats the `:root { --owo-*: ... }` CSS custom property block shared by all built-in `owo-mux://` surfaces.
fn format_built_in_surface_css_vars(theme: ThemeColors) -> String {
    let bg_window = format_hex_rgb_color(theme.bg_window);
    let bg_panel = format_hex_rgb_color(theme.bg_panel);
    let bg_surface = format_hex_rgb_color(theme.bg_surface);
    let bg_surface_hover = format_hex_rgb_color(theme.bg_surface_hover);
    let bg_surface_active = format_hex_rgb_color(theme.bg_surface_active);
    let border_subtle = format_hex_rgb_color(theme.border_subtle);
    let border_accent = format_hex_rgb_color(theme.border_accent);
    let accent = format_hex_rgb_color(theme.accent_primary);
    let text_primary = format_hex_rgb_color(theme.text_primary);
    let text_secondary = format_hex_rgb_color(theme.text_secondary);
    let text_muted = format_hex_rgb_color(theme.text_muted);
    let status_running = format_hex_rgb_color(theme.status_running);
    let status_attention = format_hex_rgb_color(theme.status_attention);
    let status_error = format_hex_rgb_color(theme.status_error);

    format!(
        ":root {{\n\
  color-scheme: dark light;\n\
  --owo-bg-window: {bg_window};\n\
  --owo-bg-panel: {bg_panel};\n\
  --owo-bg-surface: {bg_surface};\n\
  --owo-bg-surface-hover: {bg_surface_hover};\n\
  --owo-bg-surface-active: {bg_surface_active};\n\
  --owo-border-subtle: {border_subtle};\n\
  --owo-border-accent: {border_accent};\n\
  --owo-accent-primary: {accent};\n\
  --owo-text-primary: {text_primary};\n\
  --owo-text-secondary: {text_secondary};\n\
  --owo-text-muted: {text_muted};\n\
  --owo-status-running: {status_running};\n\
  --owo-status-attention: {status_attention};\n\
  --owo-status-error: {status_error};\n\
}}"
    )
}

/// Validated Ambient surface action decoded from [`BuiltInWebViewMessage::Action`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AmbientWebViewAction {
    /// Live-previews a built-in preset in the top ambient bar without persisting `ambient.json`.
    PreviewPreset {
        /// Built-in preset to preview.
        preset: AmbientPreset,
    },
    /// Live-previews a saved custom ambient in the top ambient bar without persisting `ambient.json`.
    PreviewCustom {
        /// Custom ambient identifier to preview.
        id: String,
    },
    /// Clears any active hover preview and restores the committed ambient style.
    ClearPreview,
    /// Selects and persists a built-in ambient preset.
    SelectPreset {
        /// Built-in preset to persist.
        preset: AmbientPreset,
    },
    /// Selects and persists a saved custom ambient by ID.
    SelectCustom {
        /// Custom ambient identifier to persist.
        id: String,
    },
    /// Toggles visibility of the top ambient bar.
    ToggleVisible,
    /// Deletes a saved custom ambient by ID.
    DeleteCustom {
        /// Custom ambient identifier to delete.
        id: String,
    },
}

impl AmbientWebViewAction {
    /// Parses and validates an Ambient [`BuiltInWebViewMessage::Action`] `(name, payload)` pair.
    pub fn from_built_in_action(name: &str, payload: &JsonValue) -> Result<Self, CoreError> {
        let parse_preset = || -> Result<AmbientPreset, CoreError> {
            let raw = payload
                .as_object()
                .and_then(|obj| obj.get("preset"))
                .and_then(JsonValue::as_str)
                .ok_or_else(|| CoreError::InvalidConfig {
                    key: "ipc.payload.preset".into(),
                    message: format!("ambient action `{name}` requires string `payload.preset`"),
                })?;
            AmbientPreset::from_slug(raw).ok_or_else(|| CoreError::InvalidConfig {
                key: "ipc.payload.preset".into(),
                message: format!("unknown ambient preset `{}`", raw.escape_default()),
            })
        };
        let parse_custom_id = || -> Result<String, CoreError> {
            let raw = payload
                .as_object()
                .and_then(|obj| obj.get("id"))
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CoreError::InvalidConfig {
                    key: "ipc.payload.id".into(),
                    message: format!("ambient action `{name}` requires non-empty string `payload.id`"),
                })?;
            Ok(raw.to_string())
        };
        match name {
            "preview_preset" => Ok(Self::PreviewPreset {
                preset: parse_preset()?,
            }),
            "preview_custom" => Ok(Self::PreviewCustom {
                id: parse_custom_id()?,
            }),
            "clear_preview" => Ok(Self::ClearPreview),
            "select_preset" => Ok(Self::SelectPreset {
                preset: parse_preset()?,
            }),
            "select_custom" => Ok(Self::SelectCustom {
                id: parse_custom_id()?,
            }),
            "toggle_visible" => Ok(Self::ToggleVisible),
            "delete_custom" => Ok(Self::DeleteCustom {
                id: parse_custom_id()?,
            }),
            other => Err(CoreError::InvalidConfig {
                key: "ipc.name".into(),
                message: format!("unknown ambient webview action `{}`", other.escape_default()),
            }),
        }
    }
}

/// Lightweight custom ambient summary projected into the `owo-mux://ambient` live snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CustomAmbientSummary<'a> {
    /// Stable custom ambient slug ID.
    pub id: &'a str,
    /// Human-readable display label.
    pub label: &'a str,
}

/// Pure inputs required to project live Ambient bar state into JSON for `owo-mux://ambient`.
#[derive(Debug, Clone, Copy)]
pub struct AmbientSnapshotInput<'a> {
    /// Active theme preset slug.
    pub theme: &'a str,
    /// Whether the top ambient bar is currently visible.
    pub visible: bool,
    /// Active built-in preset (fallback when no custom ambient is active).
    pub active_preset: AmbientPreset,
    /// Active custom ambient ID, if a custom ambient is currently selected.
    pub active_custom_id: Option<&'a str>,
    /// Saved custom ambients available for selection or deletion.
    pub custom_ambients: &'a [CustomAmbientSummary<'a>],
}

/// Projects live ambient state, categorized built-in presets, and saved custom ambients into the JSON snapshot consumed by `owo-mux://ambient`.
pub fn build_ambient_webview_snapshot(input: &AmbientSnapshotInput<'_>) -> JsonValue {
    let categories: Vec<JsonValue> = AmbientCategory::ALL
        .into_iter()
        .map(|category| {
            let mut item = BTreeMap::new();
            item.insert("slug".into(), JsonValue::String(category.slug().into()));
            item.insert("label".into(), JsonValue::String(category.label().into()));
            JsonValue::Object(item)
        })
        .collect();

    let presets: Vec<JsonValue> = AmbientPreset::ALL
        .into_iter()
        .map(|preset| {
            let category = preset.category();
            let mut item = BTreeMap::new();
            item.insert("slug".into(), JsonValue::String(preset.slug().into()));
            item.insert("label".into(), JsonValue::String(preset.label().into()));
            item.insert(
                "description".into(),
                JsonValue::String(preset.description().into()),
            );
            item.insert("category".into(), JsonValue::String(category.slug().into()));
            item.insert(
                "category_label".into(),
                JsonValue::String(category.label().into()),
            );
            JsonValue::Object(item)
        })
        .collect();

    let custom_ambients: Vec<JsonValue> = input
        .custom_ambients
        .iter()
        .map(|custom| {
            let mut item = BTreeMap::new();
            item.insert("id".into(), JsonValue::String(custom.id.to_string()));
            item.insert("label".into(), JsonValue::String(custom.label.to_string()));
            JsonValue::Object(item)
        })
        .collect();

    let mut root = BTreeMap::new();
    root.insert("surface".into(), MuxBuiltInSurface::Ambient.to_json());
    root.insert("theme".into(), JsonValue::String(input.theme.to_string()));
    root.insert("visible".into(), JsonValue::Bool(input.visible));
    root.insert(
        "active_preset".into(),
        JsonValue::String(input.active_preset.slug().into()),
    );
    root.insert(
        "active_custom_id".into(),
        input
            .active_custom_id
            .map_or(JsonValue::Null, |id| JsonValue::String(id.to_string())),
    );
    root.insert("categories".into(), JsonValue::Array(categories));
    root.insert("presets".into(), JsonValue::Array(presets));
    root.insert("custom_ambients".into(), JsonValue::Array(custom_ambients));
    JsonValue::Object(root)
}

/// Typed JS -> Rust IPC action sent from the built-in `owo-mux://session-tracker` WebView Session.
///
/// Focus and refresh use the top-level [`BuiltInWebViewMessage::FocusSession`] and
/// [`BuiltInWebViewMessage::RequestRefresh`] messages directly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionTrackerWebViewAction {
    /// Attaches a live unattached `tmux` pane into OwO Mux (or focuses it if already live).
    AttachUnattachedPane {
        /// Owning Host identifier.
        host_id: HostId,
        /// Remote `tmux` pane identifier (for example `%5`).
        tmux_pane_id: String,
    },
    /// Reopens a closed historical Session identified by its stable `(host_id, title, closed_at_ms)` key.
    ReopenHistory {
        /// Owning Host identifier.
        host_id: HostId,
        /// Closed Session title.
        title: String,
        /// Closed Unix epoch timestamp in milliseconds.
        closed_at_ms: u64,
    },
    /// Deletes one closed historical Session entry identified by its stable `(host_id, title, closed_at_ms)` key.
    DeleteHistory {
        /// Owning Host identifier.
        host_id: HostId,
        /// Closed Session title.
        title: String,
        /// Closed Unix epoch timestamp in milliseconds.
        closed_at_ms: u64,
    },
    /// Clears all closed Session history entries.
    ClearHistory,
    /// Closes all active user Sessions (excluding hidden `is_helper` Sessions and `SessionTracker`).
    ClearAllSessions,
    /// Idempotently launches a saved workspace preset by slug.
    LaunchWorkspacePreset {
        /// Validated workspace preset slug.
        slug: String,
    },
    /// Snapshots currently open Sessions and folders into `<slug>.toml`.
    SaveWorkspacePreset {
        /// Validated workspace preset slug.
        slug: String,
        /// Optional human-readable label (defaults to `slug` when omitted).
        label: Option<String>,
    },
    /// Safely deletes a saved workspace preset by slug.
    DeleteWorkspacePreset {
        /// Validated workspace preset slug.
        slug: String,
    },
    /// Creates a new Sidebar workspace folder from the Manage Panel.
    CreateFolder {
        /// Sanitized non-empty display name for the new folder.
        name: String,
    },
    /// Deletes a Sidebar workspace folder (keeping its member Sessions at root).
    DeleteFolder {
        /// Stable identifier of the folder to delete.
        folder_id: String,
    },
    /// Reorders a Sidebar workspace folder to `target_index` in display order.
    ReorderFolder {
        /// Stable identifier of the folder to move.
        folder_id: String,
        /// Zero-based destination index in `controller.folders()`.
        target_index: usize,
    },
    /// Configures or clears the default shell/agent startup command for new Sessions.
    SetNewSessionCommand {
        /// Normalized command string, or `None` to reset to the default login shell.
        command: Option<String>,
    },
}

impl SessionTrackerWebViewAction {
    /// Parses and validates a Session Tracker [`BuiltInWebViewMessage::Action`] `(name, payload)` pair.
    pub fn from_built_in_action(name: &str, payload: &JsonValue) -> Result<Self, CoreError> {
        let parse_history_key = || -> Result<(HostId, String, u64), CoreError> {
            let obj = payload.as_object().ok_or_else(|| CoreError::InvalidConfig {
                key: "ipc.payload".into(),
                message: format!("session-tracker action `{name}` requires object payload"),
            })?;
            let host_raw = obj
                .get("host_id")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CoreError::InvalidConfig {
                    key: "ipc.payload.host_id".into(),
                    message: format!(
                        "session-tracker action `{name}` requires non-empty `payload.host_id`"
                    ),
                })?;
            let title = obj
                .get("title")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| CoreError::InvalidConfig {
                    key: "ipc.payload.title".into(),
                    message: format!(
                        "session-tracker action `{name}` requires string `payload.title`"
                    ),
                })?;
            let closed_at_raw = obj
                .get("closed_at_ms")
                .and_then(JsonValue::as_i64)
                .ok_or_else(|| CoreError::InvalidConfig {
                    key: "ipc.payload.closed_at_ms".into(),
                    message: format!(
                        "session-tracker action `{name}` requires integer `payload.closed_at_ms`"
                    ),
                })?;
            let closed_at_ms = u64::try_from(closed_at_raw).map_err(|_| CoreError::InvalidConfig {
                key: "ipc.payload.closed_at_ms".into(),
                message: format!(
                    "session-tracker action `{name}` requires non-negative `payload.closed_at_ms`"
                ),
            })?;
            Ok((HostId::new(host_raw), title.to_string(), closed_at_ms))
        };
        match name {
            "attach_unattached_pane" => {
                let obj = payload.as_object().ok_or_else(|| CoreError::InvalidConfig {
                    key: "ipc.payload".into(),
                    message: "session-tracker action `attach_unattached_pane` requires object payload".into(),
                })?;
                let host_raw = obj
                    .get("host_id")
                    .and_then(JsonValue::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| CoreError::InvalidConfig {
                        key: "ipc.payload.host_id".into(),
                        message: "session-tracker action `attach_unattached_pane` requires non-empty `payload.host_id`".into(),
                    })?;
                let pane_raw = obj
                    .get("tmux_pane_id")
                    .and_then(JsonValue::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| CoreError::InvalidConfig {
                        key: "ipc.payload.tmux_pane_id".into(),
                        message: "session-tracker action `attach_unattached_pane` requires non-empty `payload.tmux_pane_id`".into(),
                    })?;
                Ok(Self::AttachUnattachedPane {
                    host_id: HostId::new(host_raw),
                    tmux_pane_id: pane_raw.to_string(),
                })
            }
            "reopen_history" => {
                let (host_id, title, closed_at_ms) = parse_history_key()?;
                Ok(Self::ReopenHistory {
                    host_id,
                    title,
                    closed_at_ms,
                })
            }
            "delete_history" => {
                let (host_id, title, closed_at_ms) = parse_history_key()?;
                Ok(Self::DeleteHistory {
                    host_id,
                    title,
                    closed_at_ms,
                })
            }
            "clear_history" => Ok(Self::ClearHistory),
            "clear_all_sessions" => Ok(Self::ClearAllSessions),
            "launch_workspace_preset" | "delete_workspace_preset" => {
                let obj = payload.as_object().ok_or_else(|| CoreError::InvalidConfig {
                    key: "ipc.payload".into(),
                    message: format!("session-tracker action `{name}` requires object payload"),
                })?;
                let slug_raw = obj
                    .get("slug")
                    .and_then(JsonValue::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| CoreError::InvalidConfig {
                        key: "ipc.payload.slug".into(),
                        message: format!(
                            "session-tracker action `{name}` requires non-empty `payload.slug`"
                        ),
                    })?;
                let slug =
                    validate_workspace_preset_slug(slug_raw).map_err(|err| CoreError::InvalidConfig {
                        key: "ipc.payload.slug".into(),
                        message: err.to_string(),
                    })?;
                if name == "launch_workspace_preset" {
                    Ok(Self::LaunchWorkspacePreset { slug })
                } else {
                    Ok(Self::DeleteWorkspacePreset { slug })
                }
            }
            "save_workspace_preset" => {
                let obj = payload.as_object().ok_or_else(|| CoreError::InvalidConfig {
                    key: "ipc.payload".into(),
                    message: "session-tracker action `save_workspace_preset` requires object payload".into(),
                })?;
                let slug_raw = obj
                    .get("slug")
                    .and_then(JsonValue::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| CoreError::InvalidConfig {
                        key: "ipc.payload.slug".into(),
                        message: "session-tracker action `save_workspace_preset` requires non-empty `payload.slug`".into(),
                    })?;
                let slug =
                    validate_workspace_preset_slug(slug_raw).map_err(|err| CoreError::InvalidConfig {
                        key: "ipc.payload.slug".into(),
                        message: err.to_string(),
                    })?;
                let label = match obj.get("label") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::String(raw)) => {
                        let trimmed = raw.trim();
                        (!trimmed.is_empty()).then(|| trimmed.to_string())
                    }
                    Some(_) => {
                        return Err(CoreError::InvalidConfig {
                            key: "ipc.payload.label".into(),
                            message: "session-tracker action `save_workspace_preset` requires string or null `payload.label`".into(),
                        });
                    }
                };
                Ok(Self::SaveWorkspacePreset { slug, label })
            }
            "create_folder" => {
                let obj = payload.as_object().ok_or_else(|| CoreError::InvalidConfig {
                    key: "ipc.payload".into(),
                    message: "session-tracker action `create_folder` requires object payload".into(),
                })?;
                let raw_name = obj
                    .get("name")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| CoreError::InvalidConfig {
                        key: "ipc.payload.name".into(),
                        message: "session-tracker action `create_folder` requires string `payload.name`".into(),
                    })?;
                let name = sanitize_folder_name(raw_name);
                if name.is_empty() {
                    return Err(CoreError::InvalidConfig {
                        key: "ipc.payload.name".into(),
                        message: "session-tracker action `create_folder` requires non-empty `payload.name`".into(),
                    });
                }
                Ok(Self::CreateFolder { name })
            }
            "delete_folder" => {
                let obj = payload.as_object().ok_or_else(|| CoreError::InvalidConfig {
                    key: "ipc.payload".into(),
                    message: "session-tracker action `delete_folder` requires object payload".into(),
                })?;
                let folder_id = obj
                    .get("folder_id")
                    .and_then(JsonValue::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| CoreError::InvalidConfig {
                        key: "ipc.payload.folder_id".into(),
                        message: "session-tracker action `delete_folder` requires non-empty `payload.folder_id`".into(),
                    })?;
                Ok(Self::DeleteFolder {
                    folder_id: folder_id.to_string(),
                })
            }
            "reorder_folder" => {
                let obj = payload.as_object().ok_or_else(|| CoreError::InvalidConfig {
                    key: "ipc.payload".into(),
                    message: "session-tracker action `reorder_folder` requires object payload".into(),
                })?;
                let folder_id = obj
                    .get("folder_id")
                    .and_then(JsonValue::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| CoreError::InvalidConfig {
                        key: "ipc.payload.folder_id".into(),
                        message: "session-tracker action `reorder_folder` requires non-empty `payload.folder_id`".into(),
                    })?;
                let raw_index = obj
                    .get("target_index")
                    .and_then(JsonValue::as_i64)
                    .ok_or_else(|| CoreError::InvalidConfig {
                        key: "ipc.payload.target_index".into(),
                        message: "session-tracker action `reorder_folder` requires integer `payload.target_index`".into(),
                    })?;
                let target_index = usize::try_from(raw_index).map_err(|_| CoreError::InvalidConfig {
                    key: "ipc.payload.target_index".into(),
                    message: "session-tracker action `reorder_folder` requires non-negative `payload.target_index`".into(),
                })?;
                Ok(Self::ReorderFolder {
                    folder_id: folder_id.to_string(),
                    target_index,
                })
            }
            "set_new_session_command" => {
                let obj = payload.as_object().ok_or_else(|| CoreError::InvalidConfig {
                    key: "ipc.payload".into(),
                    message: "session-tracker action `set_new_session_command` requires object payload".into(),
                })?;
                let command = match obj.get("command") {
                    None | Some(JsonValue::Null) => None,
                    Some(JsonValue::String(raw)) => sanitize_new_session_command(Some(raw)),
                    Some(_) => {
                        return Err(CoreError::InvalidConfig {
                            key: "ipc.payload.command".into(),
                            message: "session-tracker action `set_new_session_command` requires string or null `payload.command`".into(),
                        });
                    }
                };
                Ok(Self::SetNewSessionCommand { command })
            }
            other => Err(CoreError::InvalidConfig {
                key: "ipc.name".into(),
                message: format!(
                    "unknown session-tracker webview action `{}`",
                    other.escape_default()
                ),
            }),
        }
    }
}

/// Pure inputs required to project live and historical Session records into JSON for `owo-mux://session-tracker`.
#[derive(Debug, Clone, Copy)]
pub struct SessionTrackerSnapshotInput<'a> {
    /// Active theme preset slug.
    pub theme: &'a str,
    /// Currently open live Sessions in sidebar order.
    pub sessions: &'a [Session],
    /// Currently active Session ID, if any.
    pub active_session_id: Option<SessionId>,
    /// Folder ID -> human-readable folder name lookup for active Sessions.
    pub folder_names: &'a HashMap<String, String>,
    /// Ordered Sidebar workspace folders managed in the Manage Panel.
    pub folders: &'a [SessionFolder],
    /// Live unattached `tmux` panes discovered on remote Hosts.
    pub unattached_panes: &'a [UnattachedPaneItem],
    /// Closed historical Sessions from `session-history.json` (most-recent-first).
    pub history_entries: &'a [SessionHistoryEntry],
    /// Map of currently open live Sessions keyed by `(host_id, tmux_pane_id)`.
    pub live_sessions_by_pane: &'a HashMap<(HostId, String), SessionId>,
    /// Saved workspace presets from `~/.config/owo/workspaces/<slug>.toml`.
    pub workspaces: &'a [WorkspacePreset],
    /// Optional default shell/agent startup command configured in the Manage Panel.
    pub new_session_command: Option<&'a str>,
    /// Current Unix epoch timestamp in milliseconds for relative closed-age labels.
    pub now_epoch_ms: u64,
}

/// Projects active Sessions, unattached live `tmux` panes, and deduplicated closed Session history into the JSON snapshot consumed by `owo-mux://session-tracker`.
pub fn build_session_tracker_webview_snapshot(
    input: &SessionTrackerSnapshotInput<'_>,
) -> JsonValue {
    let active_sessions: Vec<JsonValue> = input
        .sessions
        .iter()
        .filter(|session| {
            !session.is_helper
                && session.built_in_webview != Some(MuxBuiltInSurface::SessionTracker)
        })
        .map(|session| {
            let agent_label: Option<&str> = session
                .agent_profile
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    (session.detected_agent != DetectedAgentKind::Shell)
                        .then_some(session.detected_agent.label())
                })
                .or_else(|| {
                    session
                        .external_app
                        .as_ref()
                        .and_then(|app| app.app_name.as_deref())
                })
                .or_else(|| session.built_in_webview.map(MuxBuiltInSurface::title));
            let folder_label = session.folder_id.as_deref().map(|id| {
                input
                    .folder_names
                    .get(id)
                    .map(String::as_str)
                    .unwrap_or(id)
            });

            let mut item = BTreeMap::new();
            item.insert("id".into(), session_id_to_json(session.id));
            item.insert("title".into(), JsonValue::String(session.title.clone()));
            item.insert(
                "host_id".into(),
                JsonValue::String(session.host_id.as_str().to_string()),
            );
            item.insert(
                "status".into(),
                JsonValue::String(session.status.as_str().to_string()),
            );
            item.insert(
                "agent".into(),
                agent_label.map_or(JsonValue::Null, |a| JsonValue::String(a.to_string())),
            );
            item.insert(
                "folder".into(),
                folder_label.map_or(JsonValue::Null, |f| JsonValue::String(f.to_string())),
            );
            item.insert(
                "working_directory".into(),
                session
                    .working_directory
                    .as_ref()
                    .map_or(JsonValue::Null, |cwd| JsonValue::String(cwd.clone())),
            );
            item.insert(
                "linked_ticket_id".into(),
                session
                    .linked_ticket_id
                    .as_ref()
                    .map_or(JsonValue::Null, |t| JsonValue::String(t.as_str().to_string())),
            );
            item.insert(
                "agent_session_id".into(),
                session
                    .agent_session_id
                    .as_ref()
                    .map_or(JsonValue::Null, |id| JsonValue::String(id.clone())),
            );
            item.insert(
                "is_active".into(),
                JsonValue::Bool(input.active_session_id == Some(session.id)),
            );
            JsonValue::Object(item)
        })
        .collect();

    let unattached_keys: HashSet<(&HostId, &str)> = input
        .unattached_panes
        .iter()
        .map(|pane| (&pane.host_id, pane.tmux_pane_id.as_str()))
        .collect();

    let unattached_panes: Vec<JsonValue> = input
        .unattached_panes
        .iter()
        .map(|pane| {
            let live_id = tracker_item_live_session_id(
                &SessionTrackerItem::UnattachedPane(pane.clone()),
                input.live_sessions_by_pane,
            );
            let mut item = BTreeMap::new();
            item.insert(
                "host_id".into(),
                JsonValue::String(pane.host_id.as_str().to_string()),
            );
            item.insert(
                "tmux_pane_id".into(),
                JsonValue::String(pane.tmux_pane_id.clone()),
            );
            item.insert("title".into(), JsonValue::String(pane.title.clone()));
            item.insert(
                "current_command".into(),
                pane.current_command
                    .as_ref()
                    .map_or(JsonValue::Null, |cmd| JsonValue::String(cmd.clone())),
            );
            item.insert(
                "working_directory".into(),
                pane.working_directory
                    .as_ref()
                    .map_or(JsonValue::Null, |cwd| JsonValue::String(cwd.clone())),
            );
            item.insert(
                "subtitle".into(),
                JsonValue::String(format_unattached_pane_subtitle(pane)),
            );
            item.insert(
                "live_session_id".into(),
                live_id.map_or(JsonValue::Null, session_id_to_json),
            );
            item.insert(
                "action".into(),
                JsonValue::String(if live_id.is_some() { "focus" } else { "attach" }.into()),
            );
            JsonValue::Object(item)
        })
        .collect();

    let history_entries: Vec<JsonValue> = input
        .history_entries
        .iter()
        .filter(|entry| {
            !entry
                .tmux_pane_id
                .as_deref()
                .is_some_and(|pane_id| unattached_keys.contains(&(&entry.host_id, pane_id)))
        })
        .map(|entry| {
            let live_id = tracker_item_live_session_id(
                &SessionTrackerItem::PreviousSession(entry.clone()),
                input.live_sessions_by_pane,
            );
            let badge = entry
                .buddy_icon
                .map(|icon| icon.label())
                .or_else(|| entry.buddy_species.map(BuddySpecies::label))
                .unwrap_or("History");
            let mut item = BTreeMap::new();
            item.insert(
                "session_id".into(),
                JsonValue::String(entry.display_session_id()),
            );
            item.insert("title".into(), JsonValue::String(entry.title.clone()));
            item.insert(
                "host_id".into(),
                JsonValue::String(entry.host_id.as_str().to_string()),
            );
            item.insert(
                "working_directory".into(),
                entry
                    .working_directory
                    .as_ref()
                    .map_or(JsonValue::Null, |cwd| JsonValue::String(cwd.clone())),
            );
            item.insert(
                "tmux_pane_id".into(),
                entry
                    .tmux_pane_id
                    .as_ref()
                    .map_or(JsonValue::Null, |p| JsonValue::String(p.clone())),
            );
            item.insert(
                "closed_at_ms".into(),
                JsonValue::Integer(i64::try_from(entry.closed_at_ms).unwrap_or(i64::MAX)),
            );
            item.insert(
                "closed_age".into(),
                JsonValue::String(format_relative_closed_age(
                    entry.closed_at_ms,
                    input.now_epoch_ms,
                )),
            );
            item.insert(
                "linked_ticket_id".into(),
                entry
                    .linked_ticket_id
                    .as_ref()
                    .map_or(JsonValue::Null, |t| JsonValue::String(t.as_str().to_string())),
            );
            item.insert(
                "agent_session_id".into(),
                entry
                    .agent_session_id
                    .as_ref()
                    .map_or(JsonValue::Null, |id| JsonValue::String(id.clone())),
            );
            item.insert("badge".into(), JsonValue::String(badge.into()));
            item.insert(
                "subtitle".into(),
                JsonValue::String(format_history_entry_subtitle(entry)),
            );
            item.insert(
                "live_session_id".into(),
                live_id.map_or(JsonValue::Null, session_id_to_json),
            );
            item.insert(
                "action".into(),
                JsonValue::String(if live_id.is_some() { "focus" } else { "reopen" }.into()),
            );
            JsonValue::Object(item)
        })
        .collect();

    let workspaces: Vec<JsonValue> = input
        .workspaces
        .iter()
        .map(|preset| {
            let hosts: Vec<JsonValue> = preset
                .sessions
                .iter()
                .map(|session| session.host.as_str())
                .collect::<BTreeSet<&str>>()
                .into_iter()
                .map(|host| JsonValue::String(host.to_string()))
                .collect();
            let mut item = BTreeMap::new();
            item.insert("slug".into(), JsonValue::String(preset.slug.clone()));
            item.insert("label".into(), JsonValue::String(preset.label.clone()));
            item.insert(
                "session_count".into(),
                JsonValue::Integer(i64::try_from(preset.sessions.len()).unwrap_or(i64::MAX)),
            );
            item.insert(
                "include_count".into(),
                JsonValue::Integer(i64::try_from(preset.include.len()).unwrap_or(i64::MAX)),
            );
            item.insert("hosts".into(), JsonValue::Array(hosts));
            JsonValue::Object(item)
        })
        .collect();

    let folders: Vec<JsonValue> = input
        .folders
        .iter()
        .map(|folder| {
            let member_count = input
                .sessions
                .iter()
                .filter(|session| {
                    !session.is_helper && session.folder_id.as_deref() == Some(folder.id.as_str())
                })
                .count();
            let mut item = BTreeMap::new();
            item.insert("id".into(), JsonValue::String(folder.id.clone()));
            item.insert("name".into(), JsonValue::String(folder.name.clone()));
            item.insert("collapsed".into(), JsonValue::Bool(folder.collapsed));
            item.insert(
                "session_count".into(),
                JsonValue::Integer(i64::try_from(member_count).unwrap_or(i64::MAX)),
            );
            JsonValue::Object(item)
        })
        .collect();

    let mut root = BTreeMap::new();
    root.insert("surface".into(), MuxBuiltInSurface::SessionTracker.to_json());
    root.insert("theme".into(), JsonValue::String(input.theme.to_string()));
    root.insert("folders".into(), JsonValue::Array(folders));
    root.insert("workspaces".into(), JsonValue::Array(workspaces));
    root.insert(
        "new_session_command".into(),
        input
            .new_session_command
            .map_or(JsonValue::Null, |cmd| JsonValue::String(cmd.to_string())),
    );
    root.insert("active_sessions".into(), JsonValue::Array(active_sessions));
    root.insert(
        "unattached_panes".into(),
        JsonValue::Array(unattached_panes),
    );
    root.insert("history_entries".into(), JsonValue::Array(history_entries));
    JsonValue::Object(root)
}

/// Renders the in-app HTML/CSS/JS shell for a built-in `owo-mux://` surface with active theme CSS variables and live bridge hooks.
pub fn render_built_in_surface_html(surface: MuxBuiltInSurface, theme: ThemeColors) -> String {
    if surface == MuxBuiltInSurface::Kanban {
        return render_kanban_surface_html(theme);
    }
    if surface == MuxBuiltInSurface::SystemMonitor {
        return render_system_monitor_surface_html(theme);
    }
    if surface == MuxBuiltInSurface::Ambient {
        return render_ambient_surface_html(theme);
    }
    if surface == MuxBuiltInSurface::SessionTracker {
        return render_session_tracker_surface_html(theme);
    }
    let css_vars = format_built_in_surface_css_vars(theme);
    let title = escape_html_text(surface.title());
    let uri = escape_html_text(&surface.uri());
    let slug = surface.slug();

    format!(
        "<!DOCTYPE html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<title>{title} — OwO Mux</title>\n\
<style>\n\
{css_vars}\n\
* {{ box-sizing: border-box; }}\n\
html, body {{ margin: 0; padding: 0; width: 100%; height: 100%; background: var(--owo-bg-window); color: var(--owo-text-primary); font-family: -apple-system, BlinkMacSystemFont, \"SF Pro Text\", sans-serif; }}\n\
main {{ max-width: 960px; margin: 0 auto; padding: 28px 32px; display: flex; flex-direction: column; gap: 16px; }}\n\
header {{ display: flex; align-items: center; justify-content: space-between; gap: 12px; border-bottom: 1px solid var(--owo-border-subtle); padding-bottom: 14px; }}\n\
.eyebrow {{ font-size: 11px; letter-spacing: 0.08em; text-transform: uppercase; color: var(--owo-accent-primary); font-weight: 600; }}\n\
h1 {{ margin: 4px 0 0 0; font-size: 20px; font-weight: 600; color: var(--owo-text-primary); }}\n\
.actions {{ display: flex; gap: 8px; }}\n\
button {{ background: var(--owo-bg-surface); color: var(--owo-text-primary); border: 1px solid var(--owo-border-subtle); border-radius: 6px; padding: 6px 12px; font-size: 12px; cursor: pointer; }}\n\
button:hover {{ background: var(--owo-bg-surface-hover); border-color: var(--owo-border-accent); }}\n\
.card {{ background: var(--owo-bg-surface); border: 1px solid var(--owo-border-subtle); border-radius: 10px; padding: 16px 20px; }}\n\
.status {{ font-size: 12px; color: var(--owo-text-secondary); margin: 0 0 10px 0; }}\n\
pre {{ margin: 0; padding: 12px; background: var(--owo-bg-panel); border: 1px solid var(--owo-border-subtle); border-radius: 6px; font-family: var(--owo-font-mono, '0xProto', ui-monospace, \"SF Mono\", Menlo, monospace); font-size: 12px; color: var(--owo-text-secondary); overflow: auto; max-height: 60vh; white-space: pre-wrap; word-break: break-word; }}\n\
</style>\n\
</head>\n\
<body data-owo-surface=\"{slug}\">\n\
<main>\n\
<header>\n\
  <div>\n\
    <div class=\"eyebrow\">Built-in Surface · {uri}</div>\n\
    <h1>{title}</h1>\n\
  </div>\n\
  <div class=\"actions\">\n\
    <button id=\"owo-refresh-btn\" type=\"button\">Refresh</button>\n\
  </div>\n\
</header>\n\
<section class=\"card\">\n\
  <p id=\"owo-status\" class=\"status\">Waiting for live state snapshot…</p>\n\
  <pre id=\"owo-state-json\">{{}}</pre>\n\
</section>\n\
</main>\n\
<script>\n\
(function() {{\n\
  const SURFACE = \"{slug}\";\n\
  const statusEl = document.getElementById(\"owo-status\");\n\
  const stateEl = document.getElementById(\"owo-state-json\");\n\
  const refreshBtn = document.getElementById(\"owo-refresh-btn\");\n\
  function postIpc(msg) {{\n\
    if (window.ipc && typeof window.ipc.postMessage === \"function\") {{\n\
      window.ipc.postMessage(JSON.stringify(msg));\n\
    }}\n\
  }}\n\
  window.__owoMuxPost = postIpc;\n\
  window.__owoMuxUpdate = function(snapshot) {{\n\
    if (statusEl) {{\n\
      statusEl.textContent = \"Live state synced\";\n\
    }}\n\
    if (stateEl) {{\n\
      stateEl.textContent = JSON.stringify(snapshot, null, 2);\n\
    }}\n\
  }};\n\
  if (refreshBtn) {{\n\
    refreshBtn.addEventListener(\"click\", function() {{\n\
      postIpc({{ type: \"request_refresh\", surface: SURFACE }});\n\
    }});\n\
  }}\n\
  postIpc({{ type: \"ready\", surface: SURFACE }});\n\
}})();\n\
</script>\n\
</body>\n\
</html>\n"
    )
}

/// Renders the interactive 4-column Kanban Board + slide-over Ticket Detail HTML/CSS/JS surface for `owo-mux://kanban`.
fn render_kanban_surface_html(theme: ThemeColors) -> String {
    let css_vars = format_built_in_surface_css_vars(theme);

    const TEMPLATE: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Kanban — OwO Mux</title>
<style>
__CSS_VARS__
* { box-sizing: border-box; }
html, body {
  margin: 0; padding: 0; width: 100%; height: 100%;
  background: var(--owo-bg-window); color: var(--owo-text-primary);
  font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", sans-serif;
  font-size: 13px; overflow: hidden;
}
#app { display: flex; flex-direction: column; width: 100%; height: 100%; }
.toolbar {
  flex-shrink: 0; display: flex; align-items: center; justify-content: space-between; gap: 12px;
  padding: 12px 18px; background: var(--owo-bg-panel); border-bottom: 1px solid var(--owo-border-subtle);
}
.toolbar-left, .toolbar-right { display: flex; align-items: center; gap: 10px; min-width: 0; }
.title-row { display: flex; align-items: center; gap: 8px; }
.title { font-size: 15px; font-weight: 600; margin: 0; }
.count-pill {
  font-size: 11px; font-weight: 600; padding: 2px 7px; border-radius: 999px;
  white-space: nowrap; flex-shrink: 0;
  background: var(--owo-bg-surface); border: 1px solid var(--owo-border-subtle); color: var(--owo-text-secondary);
}
.sync-pill {
  display: inline-flex; align-items: center; gap: 6px; font-size: 12px;
  white-space: nowrap; flex-shrink: 0;
  color: var(--owo-text-secondary); padding: 4px 9px; border-radius: 6px;
  background: var(--owo-bg-surface); border: 1px solid var(--owo-border-subtle);
}
.dot { width: 7px; height: 7px; border-radius: 50%; flex-shrink: 0; background: var(--owo-text-muted); }
.dot.healthy, .dot.running { background: var(--owo-status-running); }
.dot.syncing, .dot.attention { background: var(--owo-status-attention); }
.dot.error { background: var(--owo-status-error); }
button {
  background: var(--owo-bg-surface); color: var(--owo-text-primary);
  border: 1px solid var(--owo-border-subtle); border-radius: 6px;
  padding: 5px 10px; font-size: 12px; font-weight: 500; cursor: pointer;
  display: inline-flex; align-items: center; gap: 5px;
}
button:hover { background: var(--owo-bg-surface-hover); border-color: var(--owo-border-accent); }
button.primary { background: var(--owo-bg-surface-active); border-color: var(--owo-border-accent); }
button.subtle { background: transparent; border-color: transparent; color: var(--owo-text-secondary); padding: 3px 6px; }
button.subtle:hover { background: var(--owo-bg-surface-hover); color: var(--owo-text-primary); }
.banners { flex-shrink: 0; display: flex; flex-direction: column; gap: 6px; padding: 0 18px; }
.banners:not(:empty) { padding-top: 10px; }
.banner {
  font-size: 12px; padding: 8px 12px; border-radius: 8px;
  background: var(--owo-bg-surface); border: 1px solid var(--owo-border-subtle);
  display: flex; align-items: center; justify-content: space-between; gap: 10px;
}
.banner.error { border-color: var(--owo-status-error); color: var(--owo-status-error); }
.banner.notice { border-color: var(--owo-border-accent); color: var(--owo-text-secondary); }
.board {
  flex: 1; min-height: 0; display: grid; grid-template-columns: repeat(4, minmax(230px, 1fr));
  gap: 14px; padding: 14px 18px 18px; overflow-x: auto; overflow-y: hidden;
}
.column {
  display: flex; flex-direction: column; min-height: 0;
  background: var(--owo-bg-panel); border: 1px solid var(--owo-border-subtle); border-radius: 10px;
  overflow: hidden;
}
.col-header {
  flex-shrink: 0; display: flex; align-items: center; justify-content: space-between; gap: 8px;
  padding: 10px 12px; border-bottom: 1px solid var(--owo-border-subtle);
  font-size: 11px; font-weight: 700; letter-spacing: 0.06em; text-transform: uppercase;
}
.col-title { display: inline-flex; align-items: center; gap: 7px; color: var(--owo-text-secondary); }
.col-body {
  flex: 1; min-height: 0; overflow-y: auto; padding: 10px;
  display: flex; flex-direction: column; gap: 8px;
}
.col-empty { font-size: 12px; color: var(--owo-text-muted); text-align: center; padding: 24px 8px; }
.card {
  background: var(--owo-bg-surface); border: 1px solid var(--owo-border-subtle);
  border-radius: 8px; padding: 10px 11px; cursor: pointer;
  display: flex; flex-direction: column; gap: 7px; transition: border-color 100ms ease, background 100ms ease;
}
.card:hover { background: var(--owo-bg-surface-hover); border-color: var(--owo-border-accent); }
.card.selected { background: var(--owo-bg-surface-active); border-color: var(--owo-accent-primary); }
.card-top { display: flex; align-items: center; justify-content: space-between; gap: 6px; }
.card-id { font-size: 11px; font-weight: 600; color: var(--owo-text-secondary); font-family: var(--owo-font-mono, '0xProto', ui-monospace, "SF Mono", Menlo, monospace); }
.card-repo { font-size: 10px; color: var(--owo-text-muted); margin-left: 5px; }
.card-title { font-size: 13px; font-weight: 500; line-height: 1.35; color: var(--owo-text-primary); word-break: break-word; }
.chips { display: flex; flex-wrap: wrap; gap: 4px; }
.chip {
  font-size: 10px; padding: 2px 6px; border-radius: 4px;
  background: var(--owo-bg-panel); border: 1px solid var(--owo-border-subtle); color: var(--owo-text-secondary);
}
.chip.blocker { border-color: var(--owo-status-error); color: var(--owo-status-error); }
.chip.runbook { border-color: var(--owo-border-accent); color: var(--owo-accent-primary); }
.progress-track { width: 100%; height: 4px; border-radius: 999px; background: var(--owo-bg-panel); overflow: hidden; }
.progress-fill { height: 100%; background: var(--owo-accent-primary); border-radius: 999px; }
.session-row {
  display: flex; align-items: center; justify-content: space-between; gap: 6px;
  padding-top: 6px; border-top: 1px solid var(--owo-border-subtle);
}
.session-info { display: flex; align-items: center; gap: 6px; min-width: 0; font-size: 11px; color: var(--owo-text-secondary); }
.session-name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.drawer-backdrop {
  position: fixed; inset: 0; background: rgba(0, 0, 0, 0.45);
  display: none; justify-content: flex-end; z-index: 20;
}
.drawer-backdrop.open { display: flex; }
.drawer {
  width: min(600px, 92vw); height: 100%; background: var(--owo-bg-panel);
  border-left: 1px solid var(--owo-border-accent); display: flex; flex-direction: column;
  box-shadow: -12px 0 32px rgba(0, 0, 0, 0.4);
}
.drawer-header {
  flex-shrink: 0; padding: 14px 18px; border-bottom: 1px solid var(--owo-border-subtle);
  display: flex; align-items: flex-start; justify-content: space-between; gap: 12px;
}
.drawer-title { margin: 4px 0 0 0; font-size: 16px; font-weight: 600; line-height: 1.35; }
.drawer-actions {
  flex-shrink: 0; padding: 10px 18px; border-bottom: 1px solid var(--owo-border-subtle);
  display: flex; align-items: center; justify-content: space-between; gap: 8px; flex-wrap: wrap;
}
.drawer-body {
  flex: 1; min-height: 0; overflow-y: auto; padding: 16px 18px;
  display: flex; flex-direction: column; gap: 14px;
}
.meta-grid { display: flex; flex-wrap: wrap; gap: 10px; font-size: 12px; color: var(--owo-text-secondary); }
.section-label { font-size: 11px; font-weight: 700; text-transform: uppercase; letter-spacing: 0.05em; color: var(--owo-text-muted); margin-bottom: 6px; }
.step-list { list-style: none; margin: 8px 0 0 0; padding: 0; display: flex; flex-direction: column; gap: 4px; }
.step-item { font-size: 12px; display: flex; align-items: center; gap: 7px; color: var(--owo-text-secondary); }
.step-item.current { color: var(--owo-text-primary); font-weight: 600; }
.step-item.completed { color: var(--owo-status-running); }
.step-item.skipped { color: var(--owo-text-muted); text-decoration: line-through; }
.body-box {
  background: var(--owo-bg-window); border: 1px solid var(--owo-border-subtle);
  border-radius: 8px; padding: 12px 14px; font-size: 12.5px; line-height: 1.5;
  white-space: pre-wrap; word-break: break-word; color: var(--owo-text-primary);
}
.body-empty { color: var(--owo-text-muted); font-style: italic; }
</style>
</head>
<body data-owo-surface="kanban">
<div id="app">
  <header class="toolbar">
    <div class="toolbar-left">
      <div class="title-row">
        <h1 class="title">Tickets Kanban</h1>
        <span id="total-count" class="count-pill">0</span>
      </div>
      <button id="scope-btn" type="button">Scope: Current Repo</button>
    </div>
    <div class="toolbar-right">
      <div id="sync-pill" class="sync-pill">
        <span id="sync-dot" class="dot"></span>
        <span id="sync-label">Waiting for live state…</span>
      </div>
      <button id="retry-btn" type="button" style="display:none">Retry</button>
      <button id="refresh-btn" type="button">Refresh</button>
    </div>
  </header>
  <div id="banners" class="banners"></div>
  <main id="board" class="board"></main>
</div>
<div id="detail-backdrop" class="drawer-backdrop" role="dialog" aria-modal="true" aria-label="Ticket Detail">
  <aside class="drawer" id="detail-drawer"></aside>
</div>
<script>
(function() {
  const SURFACE = "kanban";
  const COLUMNS = [
    { key: "frontier", label: "Frontier", dotClass: "" },
    { key: "active", label: "Active", dotClass: "running" },
    { key: "needs_human", label: "Needs Human", dotClass: "attention" },
    { key: "blocked", label: "Blocked", dotClass: "error" }
  ];

  const totalCountEl = document.getElementById("total-count");
  const scopeBtn = document.getElementById("scope-btn");
  const syncDotEl = document.getElementById("sync-dot");
  const syncLabelEl = document.getElementById("sync-label");
  const retryBtn = document.getElementById("retry-btn");
  const refreshBtn = document.getElementById("refresh-btn");
  const bannersEl = document.getElementById("banners");
  const boardEl = document.getElementById("board");
  const backdropEl = document.getElementById("detail-backdrop");
  const drawerEl = document.getElementById("detail-drawer");

  let latestSnapshot = null;

  function postIpc(msg) {
    if (window.ipc && typeof window.ipc.postMessage === "function") {
      window.ipc.postMessage(JSON.stringify(msg));
    }
  }

  function postAction(name, payload) {
    postIpc({ type: "action", surface: SURFACE, name: name, payload: payload === undefined ? null : payload });
  }

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function statusDotClass(status) {
    if (status === "running" || status === "healthy") return "running";
    if (status === "needs_attention" || status === "syncing") return "attention";
    if (status === "error") return "error";
    return "";
  }

  function renderBanners(sync) {
    bannersEl.textContent = "";
    if (!sync) return;
    if (sync.config_error) {
      bannersEl.appendChild(el("div", "banner error", "Config error: " + sync.config_error));
    }
    if (sync.status_error) {
      const row = el("div", "banner error");
      row.appendChild(el("span", "", sync.status_error));
      const retry = el("button", "", "Retry");
      retry.type = "button";
      retry.addEventListener("click", function() { postAction("refresh"); });
      row.appendChild(retry);
      bannersEl.appendChild(row);
    }
    if (sync.dispatch_notice) {
      bannersEl.appendChild(el("div", "banner notice", sync.dispatch_notice));
    }
  }

  function renderCard(card, selectedId, multiRepo) {
    const node = el("article", "card" + (selectedId === card.id ? " selected" : ""));
    node.setAttribute("data-ticket-id", card.id);
    node.addEventListener("click", function() {
      postAction("select_ticket", { ticket_id: card.id });
    });

    const top = el("div", "card-top");
    const idWrap = el("div");
    idWrap.appendChild(el("span", "card-id", "#" + card.number));
    if (multiRepo && card.repository) {
      idWrap.appendChild(el("span", "card-repo", card.repository));
    }
    top.appendChild(idWrap);
    if (card.url) {
      const ghBtn = el("button", "subtle", "GitHub \u2197");
      ghBtn.type = "button";
      ghBtn.addEventListener("click", function(ev) {
        ev.stopPropagation();
        postAction("open_external_url", { url: card.url });
      });
      top.appendChild(ghBtn);
    }
    node.appendChild(top);
    node.appendChild(el("div", "card-title", card.title));

    const chips = el("div", "chips");
    if (card.runbook && card.runbook.pill_label) {
      chips.appendChild(el("span", "chip runbook", card.runbook.pill_label));
    }
    if (card.open_blocker_numbers && card.open_blocker_numbers.length > 0) {
      chips.appendChild(el("span", "chip blocker", "Blocked by #" + card.open_blocker_numbers.join(", #")));
    } else if (card.active_blocker_count > 0) {
      chips.appendChild(el("span", "chip blocker", card.active_blocker_count + " blocker(s)"));
    }
    if (card.sub_issue_total > 0) {
      chips.appendChild(el("span", "chip", card.sub_issue_completed + "/" + card.sub_issue_total + " sub-issues"));
    }
    if (card.comment_count > 0) {
      chips.appendChild(el("span", "chip", card.comment_count + " comments"));
    }
    if (Array.isArray(card.labels)) {
      card.labels.slice(0, 4).forEach(function(label) {
        if (!label.startsWith("runbook:")) {
          chips.appendChild(el("span", "chip", label));
        }
      });
    }
    if (chips.childNodes.length > 0) {
      node.appendChild(chips);
    }

    if (card.runbook && typeof card.runbook.progress_percent === "number") {
      const track = el("div", "progress-track");
      const fill = el("div", "progress-fill");
      fill.style.width = Math.max(0, Math.min(100, card.runbook.progress_percent)) + "%";
      track.appendChild(fill);
      node.appendChild(track);
    }

    if (card.linked_session) {
      const sRow = el("div", "session-row");
      const sInfo = el("div", "session-info");
      sInfo.appendChild(el("span", "dot " + statusDotClass(card.linked_session.status)));
      sInfo.appendChild(el("span", "session-name", card.linked_session.title));
      sRow.appendChild(sInfo);
      const focusBtn = el("button", "primary", "Focus");
      focusBtn.type = "button";
      focusBtn.addEventListener("click", function(ev) {
        ev.stopPropagation();
        postIpc({ type: "focus_session", session_id: card.linked_session.id });
      });
      sRow.appendChild(focusBtn);
      node.appendChild(sRow);
    }

    return node;
  }

  function renderDetailDrawer(ticket) {
    if (!ticket) {
      backdropEl.classList.remove("open");
      drawerEl.textContent = "";
      return;
    }
    backdropEl.classList.add("open");
    drawerEl.textContent = "";

    const header = el("div", "drawer-header");
    const hLeft = el("div");
    hLeft.appendChild(el("div", "card-id", ticket.repository + " #" + ticket.number));
    hLeft.appendChild(el("h2", "drawer-title", ticket.title));
    header.appendChild(hLeft);
    const closeBtn = el("button", "subtle", "\u00d7");
    closeBtn.type = "button";
    closeBtn.setAttribute("aria-label", "Close ticket detail");
    closeBtn.addEventListener("click", function() { postAction("close_detail"); });
    header.appendChild(closeBtn);
    drawerEl.appendChild(header);

    const actions = el("div", "drawer-actions");
    const aLeft = el("div", "toolbar-left");
    if (ticket.linked_session) {
      const focusBtn = el("button", "primary", "Focus Session (" + ticket.linked_session.title + ")");
      focusBtn.type = "button";
      focusBtn.addEventListener("click", function() {
        postIpc({ type: "focus_session", session_id: ticket.linked_session.id });
      });
      aLeft.appendChild(focusBtn);
    } else {
      const dispatchBtn = el("button", "primary", "Dispatch");
      dispatchBtn.type = "button";
      dispatchBtn.addEventListener("click", function() {
        postAction("dispatch_ticket", { ticket_id: ticket.id });
      });
      aLeft.appendChild(dispatchBtn);
    }
    actions.appendChild(aLeft);

    const aRight = el("div", "toolbar-right");
    if (ticket.url) {
      const ghBtn = el("button", "", "GitHub \u2197");
      ghBtn.type = "button";
      ghBtn.addEventListener("click", function() {
        postAction("open_external_url", { url: ticket.url });
      });
      aRight.appendChild(ghBtn);
    }
    actions.appendChild(aRight);
    drawerEl.appendChild(actions);

    const body = el("div", "drawer-body");
    const meta = el("div", "meta-grid");
    if (ticket.author) meta.appendChild(el("span", "", "Author: @" + ticket.author));
    if (Array.isArray(ticket.assignees) && ticket.assignees.length > 0) {
      meta.appendChild(el("span", "", "Assignees: " + ticket.assignees.map(function(a) { return "@" + a; }).join(", ")));
    }
    meta.appendChild(el("span", "", "Comments: " + (ticket.comment_count || 0)));
    if (ticket.parent_number) meta.appendChild(el("span", "", "Parent: #" + ticket.parent_number));
    if (ticket.sub_issue_total > 0) {
      meta.appendChild(el("span", "", "Sub-issues: " + ticket.sub_issue_completed + "/" + ticket.sub_issue_total));
    }
    body.appendChild(meta);

    if ((Array.isArray(ticket.labels) && ticket.labels.length > 0) || (ticket.open_blocker_numbers && ticket.open_blocker_numbers.length > 0) || ticket.active_blocker_count > 0) {
      const chips = el("div", "chips");
      if (ticket.open_blocker_numbers && ticket.open_blocker_numbers.length > 0) {
        chips.appendChild(el("span", "chip blocker", "Blocked by #" + ticket.open_blocker_numbers.join(", #")));
      } else if (ticket.active_blocker_count > 0) {
        chips.appendChild(el("span", "chip blocker", ticket.active_blocker_count + " blocker(s)"));
      }
      if (Array.isArray(ticket.labels)) {
        ticket.labels.forEach(function(label) {
          chips.appendChild(el("span", label.startsWith("runbook:") ? "chip runbook" : "chip", label));
        });
      }
      body.appendChild(chips);
    }

    if (ticket.runbook) {
      const rbSection = el("section");
      rbSection.appendChild(el("div", "section-label", "Runbook Progress · " + ticket.runbook.pill_label));
      if (typeof ticket.runbook.progress_percent === "number") {
        const track = el("div", "progress-track");
        const fill = el("div", "progress-fill");
        fill.style.width = Math.max(0, Math.min(100, ticket.runbook.progress_percent)) + "%";
        track.appendChild(fill);
        rbSection.appendChild(track);
      }
      if (Array.isArray(ticket.runbook_steps) && ticket.runbook_steps.length > 0) {
        const list = el("ul", "step-list");
        ticket.runbook_steps.forEach(function(step) {
          const icon = step.status === "completed" ? "\u2713" : step.status === "current" ? "\u25b8" : step.status === "skipped" ? "\u2013" : "\u25cb";
          const li = el("li", "step-item " + step.status, icon + " " + step.step_number + ". " + step.label);
          list.appendChild(li);
        });
        rbSection.appendChild(list);
      }
      body.appendChild(rbSection);
    }

    const descSection = el("section");
    descSection.appendChild(el("div", "section-label", "Description"));
    const bodyText = (ticket.body || "").trim();
    const box = el("div", "body-box" + (bodyText ? "" : " body-empty"), bodyText || "No description provided.");
    descSection.appendChild(box);
    body.appendChild(descSection);

    drawerEl.appendChild(body);
  }

  function render(snapshot) {
    latestSnapshot = snapshot;
    const cols = snapshot.columns || {};
    const total = COLUMNS.reduce(function(sum, col) {
      return sum + (Array.isArray(cols[col.key]) ? cols[col.key].length : 0);
    }, 0);
    totalCountEl.textContent = String(total);

    const isCurrent = snapshot.scope === "current_repo";
    scopeBtn.textContent = isCurrent
      ? ("Scope: " + (snapshot.current_repo || "Current Repo"))
      : ("Scope: All Repos (" + (snapshot.watched_repo_count || 0) + ")");

    const sync = snapshot.sync || {};
    syncDotEl.className = "dot " + statusDotClass(sync.tone);
    syncLabelEl.textContent = sync.label || "Idle";
    retryBtn.style.display = sync.show_retry ? "inline-flex" : "none";
    refreshBtn.textContent = sync.loading ? "Syncing\u2026" : "Refresh";

    renderBanners(sync);

    const multiRepo = !isCurrent && (snapshot.watched_repo_count || 0) > 1;
    boardEl.textContent = "";
    COLUMNS.forEach(function(col) {
      const cards = Array.isArray(cols[col.key]) ? cols[col.key] : [];
      const colEl = el("section", "column");
      colEl.setAttribute("data-column", col.key);

      const header = el("div", "col-header");
      const title = el("span", "col-title");
      title.appendChild(el("span", "dot " + col.dotClass));
      title.appendChild(document.createTextNode(col.label));
      header.appendChild(title);
      header.appendChild(el("span", "count-pill", String(cards.length)));
      colEl.appendChild(header);

      const body = el("div", "col-body");
      if (cards.length === 0) {
        body.appendChild(el("div", "col-empty", "No tickets"));
      } else {
        cards.forEach(function(card) {
          body.appendChild(renderCard(card, snapshot.selected_ticket_id, multiRepo));
        });
      }
      colEl.appendChild(body);
      boardEl.appendChild(colEl);
    });

    renderDetailDrawer(snapshot.selected_ticket || null);
  }

  scopeBtn.addEventListener("click", function() { postAction("toggle_repo_scope"); });
  refreshBtn.addEventListener("click", function() { postAction("refresh"); });
  retryBtn.addEventListener("click", function() { postAction("refresh"); });
  backdropEl.addEventListener("click", function(ev) {
    if (ev.target === backdropEl) postAction("close_detail");
  });
  window.addEventListener("keydown", function(ev) {
    if (ev.key === "Escape" && latestSnapshot && latestSnapshot.selected_ticket) {
      ev.preventDefault();
      postAction("close_detail");
    }
  });

  window.__owoMuxPost = postIpc;
  window.__owoMuxUpdate = render;
  postIpc({ type: "ready", surface: SURFACE });
})();
</script>
</body>
</html>
"##;

    TEMPLATE.replace("__CSS_VARS__", &css_vars)
}

/// Renders the interactive Ambient configuration HTML/CSS/JS surface for `owo-mux://ambient`.
fn render_ambient_surface_html(theme: ThemeColors) -> String {
    let css_vars = format_built_in_surface_css_vars(theme);

    const TEMPLATE: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Ambient — OwO Mux</title>
<style>
__CSS_VARS__
* { box-sizing: border-box; }
html, body {
  margin: 0;
  padding: 0;
  width: 100%;
  height: 100%;
  background: var(--owo-bg-window);
  color: var(--owo-text-primary);
  font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", sans-serif;
  font-size: 13px;
  -webkit-font-smoothing: antialiased;
}
.app {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
}
.topbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 16px 24px;
  border-bottom: 1px solid var(--owo-border-subtle);
  background: var(--owo-bg-panel);
  flex-shrink: 0;
}
.eyebrow {
  font-size: 11px;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--owo-accent-primary);
  font-weight: 600;
}
.title-row {
  display: flex;
  align-items: baseline;
  gap: 10px;
  margin-top: 2px;
}
h1 {
  margin: 0;
  font-size: 18px;
  font-weight: 600;
}
.subtitle {
  font-size: 12px;
  color: var(--owo-text-secondary);
}
.top-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}
button {
  background: var(--owo-bg-surface);
  color: var(--owo-text-primary);
  border: 1px solid var(--owo-border-subtle);
  border-radius: 7px;
  padding: 6px 12px;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition: background 0.12s ease, border-color 0.12s ease;
}
button:hover {
  background: var(--owo-bg-surface-hover);
  border-color: var(--owo-border-accent);
}
button.primary {
  background: var(--owo-bg-surface-active);
  border-color: var(--owo-accent-primary);
  color: var(--owo-text-primary);
}
button.danger {
  color: var(--owo-status-error);
  border-color: transparent;
  background: transparent;
  padding: 3px 7px;
  font-size: 11px;
}
button.danger:hover {
  background: var(--owo-bg-surface-hover);
  border-color: var(--owo-status-error);
}
.toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 12px;
  padding: 12px 24px;
  border-bottom: 1px solid var(--owo-border-subtle);
  background: var(--owo-bg-window);
  flex-shrink: 0;
}
.tabs {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.tab {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 11px;
  border-radius: 999px;
  font-size: 12px;
  background: var(--owo-bg-surface);
  color: var(--owo-text-secondary);
  border: 1px solid var(--owo-border-subtle);
}
.tab.active {
  background: var(--owo-bg-surface-active);
  color: var(--owo-text-primary);
  border-color: var(--owo-accent-primary);
  font-weight: 600;
}
.tab-count {
  font-size: 11px;
  color: var(--owo-text-muted);
}
.tab.active .tab-count {
  color: var(--owo-accent-primary);
}
.search-input {
  width: 240px;
  max-width: 100%;
  padding: 6px 11px;
  border-radius: 7px;
  border: 1px solid var(--owo-border-subtle);
  background: var(--owo-bg-panel);
  color: var(--owo-text-primary);
  font-size: 12px;
  outline: none;
}
.search-input:focus {
  border-color: var(--owo-accent-primary);
}
.search-input::placeholder {
  color: var(--owo-text-muted);
}
.content {
  flex: 1;
  overflow-y: auto;
  padding: 18px 24px 28px 24px;
  display: flex;
  flex-direction: column;
  gap: 20px;
}
.group {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.group-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 11px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.08em;
  color: var(--owo-text-muted);
  padding-bottom: 4px;
  border-bottom: 1px solid var(--owo-border-subtle);
}
.grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
  gap: 10px;
}
.card {
  position: relative;
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  gap: 8px;
  padding: 12px 14px;
  border-radius: 9px;
  background: var(--owo-bg-surface);
  border: 1px solid var(--owo-border-subtle);
  cursor: pointer;
  user-select: none;
  transition: background 0.12s ease, border-color 0.12s ease, transform 0.1s ease;
}
.card:hover {
  background: var(--owo-bg-surface-hover);
  border-color: var(--owo-border-accent);
}
.card.selected {
  background: var(--owo-bg-surface-active);
  border-color: var(--owo-accent-primary);
}
.card-top {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px;
}
.card-title {
  min-width: 0;
  font-size: 13px;
  font-weight: 600;
  color: var(--owo-text-primary);
  line-height: 1.3;
}
.card-desc {
  font-size: 11px;
  color: var(--owo-text-muted);
  line-height: 1.35;
}
.card-footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.badge {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 7px;
  border-radius: 999px;
  font-size: 10px;
  font-weight: 600;
  line-height: 1.2;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  white-space: nowrap;
  flex-shrink: 0;
  background: var(--owo-bg-panel);
  color: var(--owo-text-muted);
  border: 1px solid var(--owo-border-subtle);
}
.badge.active-badge {
  color: var(--owo-accent-primary);
  border-color: var(--owo-accent-primary);
}
.empty {
  padding: 36px 16px;
  text-align: center;
  color: var(--owo-text-muted);
  border: 1px dashed var(--owo-border-subtle);
  border-radius: 10px;
  font-size: 12px;
}
</style>
</head>
<body data-owo-surface="ambient">
<div class="app">
  <header class="topbar">
    <div>
      <div class="eyebrow">Built-in Surface · owo-mux://ambient/</div>
      <div class="title-row">
        <h1>Ambient</h1>
        <span id="ambient-subtitle" class="subtitle">Hover any style to live-preview in the top bar</span>
      </div>
    </div>
    <div class="top-actions">
      <button id="toggle-visible-btn" type="button">Show Ambient Bar</button>
      <button id="close-btn" type="button">Close</button>
    </div>
  </header>
  <div class="toolbar">
    <div id="category-tabs" class="tabs" role="tablist"></div>
    <input id="search-input" class="search-input" type="search" placeholder="Search ambient styles…" autocomplete="off">
  </div>
  <main id="content" class="content"></main>
</div>
<script>
(function() {
  const SURFACE = "ambient";
  const subtitleEl = document.getElementById("ambient-subtitle");
  const toggleBtn = document.getElementById("toggle-visible-btn");
  const closeBtn = document.getElementById("close-btn");
  const tabsEl = document.getElementById("category-tabs");
  const searchInput = document.getElementById("search-input");
  const contentEl = document.getElementById("content");

  let state = null;
  let activeTab = "all";
  let searchQuery = "";
  let previewActive = false;

  function postIpc(msg) {
    if (window.ipc && typeof window.ipc.postMessage === "function") {
      window.ipc.postMessage(JSON.stringify(msg));
    }
  }

  function postAction(name, payload) {
    postIpc({ type: "action", surface: SURFACE, name: name, payload: payload === undefined ? null : payload });
  }

  function clearPreview() {
    if (!previewActive) return;
    previewActive = false;
    postAction("clear_preview", null);
  }

  function matchesQuery(text) {
    if (!searchQuery) return true;
    return String(text || "").toLowerCase().indexOf(searchQuery) !== -1;
  }

  function buildCard(opts) {
    const card = document.createElement("div");
    card.className = opts.isSelected ? "card selected" : "card";
    card.setAttribute("role", "button");
    card.tabIndex = 0;

    const top = document.createElement("div");
    top.className = "card-top";
    const title = document.createElement("div");
    title.className = "card-title";
    title.textContent = opts.label;
    top.appendChild(title);
    if (opts.isSelected) {
      const badge = document.createElement("span");
      badge.className = "badge active-badge";
      badge.textContent = "✓ Active";
      top.appendChild(badge);
    }

    const footer = document.createElement("div");
    footer.className = "card-footer";
    const cat = document.createElement("span");
    cat.className = "badge";
    cat.textContent = opts.badge;
    footer.appendChild(cat);

    if (opts.onMoveUp) {
      const upBtn = document.createElement("button");
      upBtn.type = "button";
      upBtn.textContent = "↑";
      upBtn.title = "Move up";
      upBtn.disabled = Boolean(opts.disableMoveUp);
      upBtn.addEventListener("click", function(e) {
        e.stopPropagation();
        opts.onMoveUp();
      });
      actions.appendChild(upBtn);
    }

    if (opts.onMoveDown) {
      const downBtn = document.createElement("button");
      downBtn.type = "button";
      downBtn.textContent = "↓";
      downBtn.title = "Move down";
      downBtn.disabled = Boolean(opts.disableMoveDown);
      downBtn.addEventListener("click", function(e) {
        e.stopPropagation();
        opts.onMoveDown();
      });
      actions.appendChild(downBtn);
    }

    if (opts.onDelete) {
      const delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "danger";
      delBtn.textContent = "Delete";
      delBtn.addEventListener("click", function(e) {
        e.stopPropagation();
        opts.onDelete();
      });
      footer.appendChild(delBtn);
    }

    card.appendChild(top);
    if (opts.description) {
      const desc = document.createElement("div");
      desc.className = "card-desc";
      desc.textContent = opts.description;
      card.appendChild(desc);
    }
    card.appendChild(footer);

    card.addEventListener("mouseenter", function() {
      previewActive = true;
      opts.onPreview();
    });
    card.addEventListener("mouseleave", clearPreview);
    card.addEventListener("click", function() {
      previewActive = false;
      opts.onSelect();
    });
    card.addEventListener("keydown", function(e) {
      if (e.target !== card) return;
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        previewActive = false;
        opts.onSelect();
      }
    });
    return card;
  }

  function buildGroup(titleText, cards) {
    const section = document.createElement("section");
    section.className = "group";
    const header = document.createElement("div");
    header.className = "group-header";
    const title = document.createElement("span");
    title.textContent = titleText;
    const count = document.createElement("span");
    count.textContent = String(cards.length);
    header.appendChild(title);
    header.appendChild(count);
    const grid = document.createElement("div");
    grid.className = "grid";
    for (let i = 0; i < cards.length; i++) {
      grid.appendChild(cards[i]);
    }
    section.appendChild(header);
    section.appendChild(grid);
    return section;
  }

  function renderTabs() {
    if (!state) return;
    const presets = Array.isArray(state.presets) ? state.presets : [];
    const custom = Array.isArray(state.custom_ambients) ? state.custom_ambients : [];
    const categories = Array.isArray(state.categories) ? state.categories : [];

    const tabs = [{ slug: "all", label: "All", count: presets.length + custom.length }];
    for (let i = 0; i < categories.length; i++) {
      const c = categories[i];
      const count = presets.filter(function(p) { return p.category === c.slug; }).length;
      tabs.push({ slug: c.slug, label: c.label, count: count });
    }
    tabs.push({ slug: "custom", label: "Custom", count: custom.length });

    const nodes = tabs.map(function(t) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = activeTab === t.slug ? "tab active" : "tab";
      btn.setAttribute("role", "tab");
      btn.setAttribute("aria-selected", activeTab === t.slug ? "true" : "false");
      const lbl = document.createElement("span");
      lbl.textContent = t.label;
      const cnt = document.createElement("span");
      cnt.className = "tab-count";
      cnt.textContent = String(t.count);
      btn.appendChild(lbl);
      btn.appendChild(cnt);
      btn.addEventListener("click", function() {
        activeTab = t.slug;
        render();
      });
      return btn;
    });
    tabsEl.replaceChildren.apply(tabsEl, nodes);
  }

  function render() {
    if (!state) return;
    clearPreview();
    const visible = Boolean(state.visible);
    const activePreset = state.active_preset || "";
    const activeCustomId = state.active_custom_id || null;
    const presets = Array.isArray(state.presets) ? state.presets : [];
    const custom = Array.isArray(state.custom_ambients) ? state.custom_ambients : [];
    const categories = Array.isArray(state.categories) ? state.categories : [];

    toggleBtn.textContent = visible ? "Hide Ambient Bar" : "Show Ambient Bar";
    toggleBtn.className = visible ? "primary" : "";
    subtitleEl.textContent = visible
      ? "Hover any style to live-preview in the top bar · Click to save"
      : "Ambient bar is hidden · Click Show Ambient Bar to display it";

    renderTabs();

    const groups = [];
    if (activeTab !== "custom") {
      const catList = activeTab === "all"
        ? categories
        : categories.filter(function(c) { return c.slug === activeTab; });
      for (let i = 0; i < catList.length; i++) {
        const cat = catList[i];
        const items = presets.filter(function(p) {
          return p.category === cat.slug && (matchesQuery(p.label) || matchesQuery(p.slug) || matchesQuery(p.description || "") || matchesQuery(cat.label));
        });
        if (items.length > 0) {
          const cards = items.map(function(p) {
            return buildCard({
              label: p.label,
              description: p.description || "",
              badge: p.category_label,
              isSelected: !activeCustomId && p.slug === activePreset,
              onPreview: function() { postAction("preview_preset", { preset: p.slug }); },
              onSelect: function() { postAction("select_preset", { preset: p.slug }); }
            });
          });
          groups.push(buildGroup(cat.label, cards));
        }
      }
    }

    if (activeTab === "all" || activeTab === "custom") {
      const matchedCustom = custom.filter(function(c) {
        return matchesQuery(c.label) || matchesQuery(c.id) || matchesQuery("custom");
      });
      if (matchedCustom.length > 0) {
        const cards = matchedCustom.map(function(c) {
          return buildCard({
            label: c.label,
            badge: "Custom",
            isSelected: activeCustomId === c.id,
            onPreview: function() { postAction("preview_custom", { id: c.id }); },
            onSelect: function() { postAction("select_custom", { id: c.id }); },
            onDelete: function() { postAction("delete_custom", { id: c.id }); }
          });
        });
        groups.push(buildGroup("Custom", cards));
      }
    }

    if (groups.length === 0) {
      const empty = document.createElement("div");
      empty.className = "empty";
      empty.textContent = activeTab === "custom" && !searchQuery
        ? "No custom ambients saved yet."
        : "No ambient styles match your search.";
      contentEl.replaceChildren(empty);
    } else {
      contentEl.replaceChildren.apply(contentEl, groups);
    }
  }

  toggleBtn.addEventListener("click", function() {
    postAction("toggle_visible", null);
  });
  closeBtn.addEventListener("click", function() {
    clearPreview();
    postIpc({ type: "close_surface", surface: SURFACE });
  });
  searchInput.addEventListener("input", function() {
    searchQuery = searchInput.value.trim().toLowerCase();
    render();
  });
  window.addEventListener("blur", clearPreview);
  document.addEventListener("mouseleave", clearPreview);
  window.addEventListener("keydown", function(e) {
    if (e.key === "Escape") {
      if (searchInput.value) {
        searchInput.value = "";
        searchQuery = "";
        render();
      } else {
        clearPreview();
        postIpc({ type: "close_surface", surface: SURFACE });
      }
    }
  });

  window.__owoMuxPost = postIpc;
  window.__owoMuxUpdate = function(snapshot) {
    state = snapshot;
    render();
  };

  postIpc({ type: "ready", surface: SURFACE });
})();
</script>
</body>
</html>
"##;

    TEMPLATE.replace("__CSS_VARS__", &css_vars)
}

/// Renders the interactive built-in `owo-mux://session-tracker/` WebView surface with live search,
/// section filters, keyboard navigation, and IPC actions for active, unattached, and historical Sessions.
fn render_session_tracker_surface_html(theme: ThemeColors) -> String {
    let css_vars = format_built_in_surface_css_vars(theme);
    const TEMPLATE: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Session Tracker — OwO Mux</title>
<style>
__CSS_VARS__
* { box-sizing: border-box; }
html, body {
  margin: 0;
  padding: 0;
  width: 100%;
  height: 100%;
  background: var(--owo-bg-window);
  color: var(--owo-text-primary);
  font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", sans-serif;
  font-size: 13px;
  overflow: hidden;
}
.app { display: flex; flex-direction: column; height: 100%; }
.topbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 12px 18px;
  background: var(--owo-bg-panel);
  border-bottom: 1px solid var(--owo-border-subtle);
  flex-shrink: 0;
}
.eyebrow {
  font-size: 10px;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--owo-accent-primary);
  font-weight: 700;
}
.title-row { display: flex; align-items: baseline; gap: 10px; }
h1 { margin: 2px 0 0; font-size: 17px; font-weight: 600; }
.subtitle { color: var(--owo-text-muted); font-size: 12px; }
.top-actions { display: flex; align-items: center; gap: 8px; }
button {
  appearance: none;
  border: 1px solid var(--owo-border-subtle);
  background: var(--owo-bg-surface);
  color: var(--owo-text-primary);
  border-radius: 6px;
  padding: 6px 10px;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
}
button:hover { background: var(--owo-bg-surface-hover); border-color: var(--owo-border-accent); }
button.primary {
  background: var(--owo-accent-primary);
  border-color: var(--owo-accent-primary);
  color: var(--owo-bg-window);
  font-weight: 600;
}
button.danger { color: var(--owo-status-error); }
button.danger:hover { border-color: var(--owo-status-error); }
button.hold-action {
  position: relative;
  overflow: hidden;
  user-select: none;
  -webkit-user-select: none;
  touch-action: none;
  --hold-progress: 0%;
}
button.hold-action::before {
  content: "";
  position: absolute;
  inset: 0;
  width: var(--hold-progress);
  background: var(--owo-status-error);
  opacity: 0.30;
  pointer-events: none;
}
button.hold-action.holding {
  border-color: var(--owo-status-error);
  color: var(--owo-text-primary);
}
button.hold-action.holding::before {
  opacity: 0.42;
}
button:disabled { opacity: 0.45; cursor: default; }
button:disabled:hover { background: var(--owo-bg-surface); border-color: var(--owo-border-subtle); }
.toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 18px;
  background: var(--owo-bg-window);
  border-bottom: 1px solid var(--owo-border-subtle);
  flex-shrink: 0;
  flex-wrap: wrap;
}
.tabs { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
.tab {
  border-radius: 999px;
  padding: 4px 12px;
  font-size: 12px;
  color: var(--owo-text-secondary);
}
.tab.active {
  background: var(--owo-accent-primary);
  border-color: var(--owo-accent-primary);
  color: var(--owo-bg-window);
  font-weight: 600;
}
.search-input {
  flex: 1 1 240px;
  max-width: 380px;
  padding: 6px 10px;
  border-radius: 6px;
  border: 1px solid var(--owo-border-subtle);
  background: var(--owo-bg-surface);
  color: var(--owo-text-primary);
  font-size: 12px;
  outline: none;
}
.search-input:focus { border-color: var(--owo-accent-primary); }
.content {
  flex: 1;
  overflow-y: auto;
  padding: 16px 18px 24px;
  display: flex;
  flex-direction: column;
  gap: 18px;
}
.section { display: flex; flex-direction: column; gap: 8px; }
.section-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--owo-text-muted);
}
.rows { display: flex; flex-direction: column; gap: 6px; }
.row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 12px;
  border-radius: 8px;
  background: var(--owo-bg-panel);
  border: 1px solid var(--owo-border-subtle);
  cursor: pointer;
  transition: border-color 100ms ease, background 100ms ease;
}
.row:hover, .row.selected {
  background: var(--owo-bg-surface);
  border-color: var(--owo-border-accent);
}
.row-main { min-width: 0; flex: 1; display: flex; flex-direction: column; gap: 4px; }
.row-top { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.row-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--owo-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.row-meta {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  font-size: 11px;
  color: var(--owo-text-muted);
}
.dot {
  width: 8px;
  height: 8px;
  border-radius: 999px;
  flex-shrink: 0;
  background: var(--owo-text-muted);
}
.dot.running { background: var(--owo-status-running); }
.dot.attention { background: var(--owo-status-attention); }
.dot.error { background: var(--owo-status-error); }
.badge {
  font-size: 10px;
  font-weight: 600;
  line-height: 1.2;
  padding: 2px 6px;
  border-radius: 999px;
  white-space: nowrap;
  flex-shrink: 0;
  border: 1px solid var(--owo-border-subtle);
  background: var(--owo-bg-surface);
  color: var(--owo-text-secondary);
}
.badge.live {
  color: var(--owo-status-running);
  border-color: var(--owo-status-running);
}
.badge.ticket {
  color: var(--owo-accent-primary);
  border-color: var(--owo-border-accent);
}
.badge.session-id {
  font-family: var(--owo-font-mono, '0xProto', ui-monospace, "SF Mono", Menlo, monospace);
  font-weight: 500;
  color: var(--owo-text-secondary);
}
.row-actions { display: flex; align-items: center; gap: 6px; flex-shrink: 0; }
.workspace-form {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  padding: 10px 12px;
  border-radius: 8px;
  background: var(--owo-bg-panel);
  border: 1px dashed var(--owo-border-subtle);
}
.workspace-input {
  flex: 1 1 140px;
  min-width: 120px;
  padding: 6px 10px;
  border-radius: 6px;
  border: 1px solid var(--owo-border-subtle);
  background: var(--owo-bg-surface);
  color: var(--owo-text-primary);
  font-size: 12px;
  outline: none;
}
.workspace-input:focus { border-color: var(--owo-accent-primary); }
.workspace-form-label {
  font-size: 11px;
  font-weight: 600;
  color: var(--owo-text-secondary);
}
.empty {
  padding: 28px 16px;
  text-align: center;
  color: var(--owo-text-muted);
  border: 1px dashed var(--owo-border-subtle);
  border-radius: 10px;
  font-size: 12px;
}
.footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 8px 18px;
  background: var(--owo-bg-panel);
  border-top: 1px solid var(--owo-border-subtle);
  font-size: 11px;
  color: var(--owo-text-muted);
  flex-shrink: 0;
}
</style>
</head>
<body data-owo-surface="session-tracker">
<div class="app">
  <header class="topbar">
    <div>
      <div class="eyebrow">Built-in Surface · owo-mux://session-tracker/</div>
      <div class="title-row">
        <h1>Manage</h1>
        <span id="tracker-subtitle" class="subtitle">Workspaces, new session command, active sessions, and session history</span>
      </div>
    </div>
    <div class="top-actions">
      <button id="refresh-btn" type="button">Refresh</button>
      <button id="clear-all-sessions-btn" class="danger hold-action" type="button" title="Hold to Clear All Sessions">Clear All Sessions</button>
      <button id="clear-history-btn" class="danger hold-action" type="button" title="Hold to Clear History">Clear History</button>
      <button id="close-btn" type="button">Close</button>
    </div>
  </header>
  <div class="toolbar">
    <div id="filter-tabs" class="tabs" role="tablist"></div>
    <input id="search-input" class="search-input" type="search" placeholder="Search sessions, IDs, hosts, folders, agents, tickets…" autocomplete="off">
  </div>
  <main id="content" class="content"></main>
  <footer class="footer">
    <span id="footer-counts">Loading…</span>
    <span>↑↓ Navigate · ↵ Focus / Attach / Reopen · Esc Close</span>
  </footer>
</div>
<script>
(function() {
  const SURFACE = "session-tracker";
  const subtitleEl = document.getElementById("tracker-subtitle");
  const refreshBtn = document.getElementById("refresh-btn");
  const clearAllSessionsBtn = document.getElementById("clear-all-sessions-btn");
  const clearHistoryBtn = document.getElementById("clear-history-btn");
  const closeBtn = document.getElementById("close-btn");
  const tabsEl = document.getElementById("filter-tabs");
  const searchInput = document.getElementById("search-input");
  const contentEl = document.getElementById("content");
  const footerCountsEl = document.getElementById("footer-counts");

  let state = null;
  let activeTab = "all";
  let searchQuery = "";
  let selectedIndex = 0;
  let visibleActions = [];
  const HOLD_CONFIRM_MS = 850;
  let activeHoldCancel = null;

  function cancelActiveHold() {
    if (typeof activeHoldCancel === "function") {
      const cancel = activeHoldCancel;
      activeHoldCancel = null;
      cancel();
    }
  }

  function attachHoldAction(btn, onConfirm, label) {
    btn.classList.add("hold-action");
    btn.dataset.holdMs = String(HOLD_CONFIRM_MS);
    if (label && !btn.title) {
      btn.title = "Hold to " + label;
    }

    let holdActive = false;
    let holdStart = 0;
    let holdRaf = null;
    let holdKey = null;

    function cancelHold() {
      if (holdRaf !== null) {
        cancelAnimationFrame(holdRaf);
        holdRaf = null;
      }
      holdKey = null;
      holdActive = false;
      if (activeHoldCancel === cancelHold) {
        activeHoldCancel = null;
      }
      btn.classList.remove("holding");
      btn.style.setProperty("--hold-progress", "0%");
    }

    function tick(now) {
      if (!holdActive || btn.disabled || !btn.isConnected) {
        cancelHold();
        return;
      }
      const elapsed = now - holdStart;
      const pct = Math.min(100, Math.max(0, (elapsed / HOLD_CONFIRM_MS) * 100));
      btn.style.setProperty("--hold-progress", pct.toFixed(1) + "%");
      if (elapsed >= HOLD_CONFIRM_MS) {
        cancelHold();
        onConfirm();
        return;
      }
      holdRaf = requestAnimationFrame(tick);
    }

    function startHold(key) {
      if (btn.disabled || holdActive) return;
      cancelActiveHold();
      holdActive = true;
      holdStart = performance.now();
      holdKey = key;
      activeHoldCancel = cancelHold;
      btn.classList.add("holding");
      btn.style.setProperty("--hold-progress", "0%");
      holdRaf = requestAnimationFrame(tick);
    }

    btn.addEventListener("pointerdown", function(e) {
      e.stopPropagation();
      if (e.button !== 0 || btn.disabled) return;
      e.preventDefault();
      startHold(null);
    });
    btn.addEventListener("pointerup", function(e) {
      e.stopPropagation();
      cancelHold();
    });
    btn.addEventListener("pointerleave", cancelHold);
    btn.addEventListener("pointercancel", cancelHold);
    btn.addEventListener("blur", cancelHold);
    btn.addEventListener("click", function(e) {
      e.stopPropagation();
      e.preventDefault();
    });
    btn.addEventListener("keydown", function(e) {
      if (e.key === " " || e.key === "Enter") {
        e.stopPropagation();
        e.preventDefault();
        if (!e.repeat && !holdActive) {
          startHold(e.key);
        }
      } else if (e.key === "Escape" && holdActive) {
        e.stopPropagation();
        cancelHold();
      }
    });
    btn.addEventListener("keyup", function(e) {
      if (holdKey !== null && e.key === holdKey) {
        e.stopPropagation();
        cancelHold();
      }
    });

    return cancelHold;
  }

  window.addEventListener("blur", cancelActiveHold);
  document.addEventListener("visibilitychange", function() {
    if (document.hidden) cancelActiveHold();
  });

  function postIpc(msg) {
    if (window.ipc && typeof window.ipc.postMessage === "function") {
      window.ipc.postMessage(JSON.stringify(msg));
    }
  }

  function postAction(name, payload) {
    postIpc({ type: "action", surface: SURFACE, name: name, payload: payload === undefined ? null : payload });
  }

  function matchesQuery(fields) {
    if (!searchQuery) return true;
    const tokens = searchQuery.split(/\s+/).filter(Boolean);
    const haystack = fields.filter(Boolean).join(" ").toLowerCase();
    for (let i = 0; i < tokens.length; i++) {
      if (haystack.indexOf(tokens[i]) === -1) return false;
    }
    return true;
  }

  function statusDotClass(status) {
    if (status === "running" || status === "thinking" || status === "streaming") return "dot running";
    if (status === "needs_attention" || status === "waiting") return "dot attention";
    if (status === "error" || status === "exited") return "dot error";
    return "dot";
  }

  function renderTabs(counts) {
    const defs = [
      { id: "all", label: "All (" + (counts.workspaces + counts.active + counts.unattached + counts.history) + ")" },
      { id: "workspaces", label: "Workspaces (" + counts.workspaces + ")" },
      { id: "active", label: "Active (" + counts.active + ")" },
      { id: "unattached", label: "Unattached (" + counts.unattached + ")" },
      { id: "history", label: "History (" + counts.history + ")" }
    ];
    const nodes = defs.map(function(def) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = activeTab === def.id ? "tab active" : "tab";
      btn.textContent = def.label;
      btn.addEventListener("click", function() {
        activeTab = def.id;
        selectedIndex = 0;
        render();
      });
      return btn;
    });
    tabsEl.replaceChildren.apply(tabsEl, nodes);
  }

  function buildRow(opts, flatIdx) {
    const row = document.createElement("div");
    row.className = flatIdx === selectedIndex ? "row selected" : "row";
    row.setAttribute("role", "button");
    row.tabIndex = 0;
    row.dataset.flatIdx = String(flatIdx);

    const main = document.createElement("div");
    main.className = "row-main";

    const top = document.createElement("div");
    top.className = "row-top";

    if (opts.dotClass) {
      const dot = document.createElement("span");
      dot.className = opts.dotClass;
      top.appendChild(dot);
    }

    const title = document.createElement("span");
    title.className = "row-title";
    title.textContent = opts.title;
    top.appendChild(title);

    for (let i = 0; i < opts.badges.length; i++) {
      const b = opts.badges[i];
      const badge = document.createElement("span");
      badge.className = b.cls ? "badge " + b.cls : "badge";
      badge.textContent = b.text;
      if (b.title) badge.title = b.title;
      top.appendChild(badge);
    }

    const meta = document.createElement("div");
    meta.className = "row-meta";
    meta.textContent = opts.meta;

    main.appendChild(top);
    main.appendChild(meta);

    const actions = document.createElement("div");
    actions.className = "row-actions";

    const primaryBtn = document.createElement("button");
    primaryBtn.type = "button";
    primaryBtn.className = "primary";
    primaryBtn.textContent = opts.actionLabel;
    primaryBtn.addEventListener("click", function(e) {
      e.stopPropagation();
      opts.onActivate();
    });
    actions.appendChild(primaryBtn);

    if (opts.copySessionId) {
      const copyBtn = document.createElement("button");
      copyBtn.type = "button";
      copyBtn.textContent = "Copy ID";
      copyBtn.title = "Copy coding agent session ID: " + opts.copySessionId;
      copyBtn.addEventListener("click", function(e) {
        e.stopPropagation();
        if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
          navigator.clipboard.writeText(opts.copySessionId).then(function() {
            copyBtn.textContent = "Copied";
            setTimeout(function() { copyBtn.textContent = "Copy ID"; }, 1200);
          }).catch(function() {});
        }
      });
      actions.appendChild(copyBtn);
    }

    if (opts.onMoveUp) {
      const upBtn = document.createElement("button");
      upBtn.type = "button";
      upBtn.textContent = "↑";
      upBtn.title = "Move up";
      upBtn.disabled = Boolean(opts.disableMoveUp);
      upBtn.addEventListener("click", function(e) {
        e.stopPropagation();
        opts.onMoveUp();
      });
      actions.appendChild(upBtn);
    }

    if (opts.onMoveDown) {
      const downBtn = document.createElement("button");
      downBtn.type = "button";
      downBtn.textContent = "↓";
      downBtn.title = "Move down";
      downBtn.disabled = Boolean(opts.disableMoveDown);
      downBtn.addEventListener("click", function(e) {
        e.stopPropagation();
        opts.onMoveDown();
      });
      actions.appendChild(downBtn);
    }

    if (opts.onDelete) {
      const delBtn = document.createElement("button");
      const delLabel = opts.deleteLabel || "Remove";
      delBtn.type = "button";
      delBtn.className = "danger hold-action";
      delBtn.textContent = delLabel;
      attachHoldAction(delBtn, opts.onDelete, delLabel);
      actions.appendChild(delBtn);
    }

    row.appendChild(main);
    row.appendChild(actions);

    row.addEventListener("mouseenter", function() {
      selectedIndex = flatIdx;
      updateSelectionHighlight();
    });
    row.addEventListener("click", function() {
      opts.onActivate();
    });
    row.addEventListener("keydown", function(e) {
      if (e.target !== row) return;
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        opts.onActivate();
      }
    });
    return row;
  }

  function updateSelectionHighlight() {
    const rows = contentEl.querySelectorAll(".row");
    for (let i = 0; i < rows.length; i++) {
      const idx = Number(rows[i].dataset.flatIdx);
      if (idx === selectedIndex) {
        rows[i].classList.add("selected");
      } else {
        rows[i].classList.remove("selected");
      }
    }
  }

  function buildSection(heading, rows) {
    const section = document.createElement("section");
    section.className = "section";
    const header = document.createElement("div");
    header.className = "section-header";
    header.textContent = heading + " (" + rows.length + ")";
    const list = document.createElement("div");
    list.className = "rows";
    list.replaceChildren.apply(list, rows);
    section.appendChild(header);
    section.appendChild(list);
    return section;
  }

  const folderForm = document.createElement("form");
  folderForm.className = "workspace-form";
  const folderFormLabel = document.createElement("span");
  folderFormLabel.className = "workspace-form-label";
  folderFormLabel.textContent = "Workspace Folder:";
  const folderNameInput = document.createElement("input");
  folderNameInput.className = "workspace-input";
  folderNameInput.type = "text";
  folderNameInput.placeholder = "New folder name (e.g. OwO-Workshop)";
  folderNameInput.autocomplete = "off";
  folderNameInput.setAttribute("aria-label", "Workspace folder name");
  const folderAddBtn = document.createElement("button");
  folderAddBtn.type = "submit";
  folderAddBtn.className = "primary";
  folderAddBtn.textContent = "Add Folder";
  folderForm.appendChild(folderFormLabel);
  folderForm.appendChild(folderNameInput);
  folderForm.appendChild(folderAddBtn);
  folderForm.addEventListener("submit", function(e) {
    e.preventDefault();
    const name = folderNameInput.value.trim();
    if (!name) {
      folderNameInput.focus();
      return;
    }
    postAction("create_folder", { name: name });
    folderNameInput.value = "";
  });

  const cmdForm = document.createElement("form");
  cmdForm.className = "workspace-form";
  const cmdFormLabel = document.createElement("span");
  cmdFormLabel.className = "workspace-form-label";
  cmdFormLabel.textContent = "New Session Command:";
  const cmdInput = document.createElement("input");
  cmdInput.id = "new-session-command-input";
  cmdInput.className = "workspace-input";
  cmdInput.type = "text";
  cmdInput.placeholder = "Default shell / agent command (e.g. zsh, claude, codex)";
  cmdInput.autocomplete = "off";
  cmdInput.setAttribute("aria-label", "New session startup command");
  const cmdSaveBtn = document.createElement("button");
  cmdSaveBtn.type = "submit";
  cmdSaveBtn.className = "primary";
  cmdSaveBtn.textContent = "Save";
  const cmdResetBtn = document.createElement("button");
  cmdResetBtn.type = "button";
  cmdResetBtn.textContent = "Reset";
  cmdForm.appendChild(cmdFormLabel);
  cmdForm.appendChild(cmdInput);
  cmdForm.appendChild(cmdSaveBtn);
  cmdForm.appendChild(cmdResetBtn);
  cmdForm.addEventListener("submit", function(e) {
    e.preventDefault();
    const command = cmdInput.value.trim();
    postAction("set_new_session_command", { command: command || null });
  });
  cmdResetBtn.addEventListener("click", function() {
    cmdInput.value = "";
    postAction("set_new_session_command", { command: null });
  });

  const workspaceForm = document.createElement("form");
  workspaceForm.className = "workspace-form";
  const workspaceFormLabel = document.createElement("span");
  workspaceFormLabel.className = "workspace-form-label";
  workspaceFormLabel.textContent = "Save Current Workspace:";
  const workspaceSlugInput = document.createElement("input");
  workspaceSlugInput.className = "workspace-input";
  workspaceSlugInput.type = "text";
  workspaceSlugInput.placeholder = "slug (e.g. owo-work)";
  workspaceSlugInput.autocomplete = "off";
  workspaceSlugInput.setAttribute("aria-label", "Workspace slug");
  const workspaceLabelInput = document.createElement("input");
  workspaceLabelInput.className = "workspace-input";
  workspaceLabelInput.type = "text";
  workspaceLabelInput.placeholder = "Label (optional)";
  workspaceLabelInput.autocomplete = "off";
  workspaceLabelInput.setAttribute("aria-label", "Workspace label");
  const workspaceSaveBtn = document.createElement("button");
  workspaceSaveBtn.type = "submit";
  workspaceSaveBtn.className = "primary";
  workspaceSaveBtn.textContent = "Save";
  workspaceForm.appendChild(workspaceFormLabel);
  workspaceForm.appendChild(workspaceSlugInput);
  workspaceForm.appendChild(workspaceLabelInput);
  workspaceForm.appendChild(workspaceSaveBtn);
  workspaceForm.addEventListener("submit", function(e) {
    e.preventDefault();
    const slug = workspaceSlugInput.value.trim();
    if (!slug) {
      workspaceSlugInput.focus();
      return;
    }
    const label = workspaceLabelInput.value.trim();
    postAction("save_workspace_preset", { slug: slug, label: label || null });
    workspaceSlugInput.value = "";
    workspaceLabelInput.value = "";
  });

  function render() {
    if (!state) return;
    const folders = Array.isArray(state.folders) ? state.folders : [];
    const workspaces = Array.isArray(state.workspaces) ? state.workspaces : [];
    const activeSessions = Array.isArray(state.active_sessions) ? state.active_sessions : [];
    const unattachedPanes = Array.isArray(state.unattached_panes) ? state.unattached_panes : [];
    const historyEntries = Array.isArray(state.history_entries) ? state.history_entries : [];
    if (document.activeElement !== cmdInput) {
      cmdInput.value = typeof state.new_session_command === "string" ? state.new_session_command : "";
    }
    const counts = {
      workspaces: folders.length + workspaces.length,
      active: activeSessions.length,
      unattached: unattachedPanes.length,
      history: historyEntries.length
    };

    renderTabs(counts);
    clearAllSessionsBtn.disabled = counts.active === 0;
    if (counts.active === 0) {
      cancelClearAllHold();
    }
    clearHistoryBtn.disabled = counts.history === 0;
    if (counts.history === 0) {
      cancelClearHistoryHold();
    }
    footerCountsEl.textContent = folders.length + " folders · " + workspaces.length + " presets · " + counts.active + " active · " + counts.history + " history";
    subtitleEl.textContent = counts.workspaces + " workspaces · " + counts.active + " active · " + counts.history + " history";

    const filteredFolders = (activeTab === "all" || activeTab === "workspaces")
      ? folders.filter(function(f) {
          return matchesQuery([f.name, f.id]);
        })
      : [];
    const filteredWorkspaces = (activeTab === "all" || activeTab === "workspaces")
      ? workspaces.filter(function(w) {
          const hosts = Array.isArray(w.hosts) ? w.hosts.join(" ") : "";
          return matchesQuery([w.slug, w.label, hosts]);
        })
      : [];
    const filteredActive = (activeTab === "all" || activeTab === "active")
      ? activeSessions.filter(function(s) {
          return matchesQuery([s.title, s.host_id, s.status, s.agent, s.folder, s.working_directory, s.linked_ticket_id, s.agent_session_id]);
        })
      : [];
    const filteredUnattached = (activeTab === "all" || activeTab === "unattached")
      ? unattachedPanes.filter(function(p) {
          return matchesQuery([p.title, p.host_id, p.tmux_pane_id, p.current_command, p.working_directory, p.subtitle]);
        })
      : [];
    const filteredHistory = (activeTab === "all" || activeTab === "history")
      ? historyEntries.filter(function(h) {
          return matchesQuery([h.title, h.session_id, h.host_id, h.working_directory, h.tmux_pane_id, h.linked_ticket_id, h.agent_session_id, h.badge, h.subtitle]);
        })
      : [];

    visibleActions = [];
    const total = filteredFolders.length + filteredWorkspaces.length + filteredActive.length + filteredUnattached.length + filteredHistory.length;
    if (total === 0) {
      selectedIndex = 0;
    } else if (selectedIndex >= total) {
      selectedIndex = total - 1;
    }

    const sections = [];
    let flatIdx = 0;

    if (activeTab === "all" || activeTab === "workspaces") {
      if (!searchQuery) {
        const cmdSection = document.createElement("section");
        cmdSection.className = "section";
        const cmdHeader = document.createElement("div");
        cmdHeader.className = "section-header";
        cmdHeader.textContent = "New Session Command";
        cmdSection.appendChild(cmdHeader);
        cmdSection.appendChild(cmdForm);
        sections.push(cmdSection);
      }

      const showWorkspacesSection = filteredFolders.length > 0 || filteredWorkspaces.length > 0 || !searchQuery;
      if (showWorkspacesSection) {
        const wsSection = document.createElement("section");
        wsSection.className = "section";
        const wsHeader = document.createElement("div");
        wsHeader.className = "section-header";
        wsHeader.textContent = "Workspaces (" + (filteredFolders.length + filteredWorkspaces.length) + ")";
        wsSection.appendChild(wsHeader);
        wsSection.appendChild(folderForm);
        wsSection.appendChild(workspaceForm);
        const rows = [];
        for (let i = 0; i < filteredFolders.length; i++) {
          const f = filteredFolders[i];
          const folderIndex = folders.findIndex(function(item) { return item.id === f.id; });
          const count = Number(f.session_count || 0);
          const badges = [
            { text: f.id, cls: "session-id" },
            { text: count + (count === 1 ? " session" : " sessions"), cls: "" }
          ];
          const activate = function() {
            if (folderIndex > 0) {
              postAction("reorder_folder", { folder_id: f.id, target_index: folderIndex - 1 });
            }
          };
          visibleActions.push(activate);
          rows.push(buildRow({
            title: f.name,
            dotClass: "dot",
            badges: badges,
            meta: f.collapsed ? "Collapsed workspace folder" : "Expanded workspace folder",
            actionLabel: "Folder",
            deleteLabel: "Remove",
            disableMoveUp: folderIndex <= 0,
            disableMoveDown: folderIndex < 0 || folderIndex >= folders.length - 1,
            onMoveUp: function() {
              if (folderIndex > 0) {
                postAction("reorder_folder", { folder_id: f.id, target_index: folderIndex - 1 });
              }
            },
            onMoveDown: function() {
              if (folderIndex >= 0 && folderIndex < folders.length - 1) {
                postAction("reorder_folder", { folder_id: f.id, target_index: folderIndex + 1 });
              }
            },
            onActivate: activate,
            onDelete: function() { postAction("delete_folder", { folder_id: f.id }); }
          }, flatIdx++));
        }
        for (let i = 0; i < filteredWorkspaces.length; i++) {
          const w = filteredWorkspaces[i];
          const badges = [{ text: w.slug, cls: "session-id" }];
          const count = Number(w.session_count || 0);
          badges.push({ text: count + (count === 1 ? " session" : " sessions"), cls: "" });
          if (w.include_count > 0) {
            badges.push({ text: "+" + w.include_count + " included", cls: "" });
          }
          const hosts = Array.isArray(w.hosts) && w.hosts.length > 0 ? w.hosts.join(", ") : "no sessions";
          const activate = function() { postAction("launch_workspace_preset", { slug: w.slug }); };
          visibleActions.push(activate);
          rows.push(buildRow({
            title: w.label || w.slug,
            dotClass: "dot running",
            badges: badges,
            meta: hosts,
            actionLabel: "Launch",
            deleteLabel: "Delete",
            onActivate: activate,
            onDelete: function() { postAction("delete_workspace_preset", { slug: w.slug }); }
          }, flatIdx++));
        }
        if (rows.length > 0) {
          const list = document.createElement("div");
          list.className = "rows";
          list.replaceChildren.apply(list, rows);
          wsSection.appendChild(list);
        }
        sections.push(wsSection);
      }
    }

    if (filteredActive.length > 0) {
      const rows = filteredActive.map(function(s) {
        const badges = [];
        if (s.is_active) badges.push({ text: "Current", cls: "live" });
        if (s.status) badges.push({ text: s.status, cls: "" });
        if (s.agent) badges.push({ text: s.agent, cls: "" });
        if (s.folder) badges.push({ text: s.folder, cls: "" });
        if (s.linked_ticket_id) badges.push({ text: s.linked_ticket_id, cls: "ticket" });
        if (s.agent_session_id) badges.push({ text: s.agent_session_id, cls: "session-id", title: "Agent session ID: " + s.agent_session_id });
        const metaParts = [s.host_id];
        if (s.working_directory) metaParts.push(s.working_directory);
        const activate = function() { postIpc({ type: "focus_session", session_id: s.id }); };
        visibleActions.push(activate);
        return buildRow({
          title: s.title,
          dotClass: statusDotClass(s.status),
          badges: badges,
          meta: metaParts.join(" · "),
          actionLabel: "Focus",
          copySessionId: s.agent_session_id || null,
          onActivate: activate
        }, flatIdx++);
      });
      sections.push(buildSection("Active Sessions", rows));
    }

    if (filteredUnattached.length > 0) {
      const rows = filteredUnattached.map(function(p) {
        const badges = [{ text: "Live Pane", cls: "live" }];
        if (p.current_command) badges.push({ text: p.current_command, cls: "" });
        badges.push({ text: p.tmux_pane_id, cls: "" });
        const isLive = p.action === "focus" && p.live_session_id;
        const activate = isLive
          ? function() { postIpc({ type: "focus_session", session_id: p.live_session_id }); }
          : function() { postAction("attach_unattached_pane", { host_id: p.host_id, tmux_pane_id: p.tmux_pane_id }); };
        visibleActions.push(activate);
        return buildRow({
          title: p.title,
          dotClass: "dot running",
          badges: badges,
          meta: p.subtitle,
          actionLabel: isLive ? "Focus" : "Attach",
          onActivate: activate
        }, flatIdx++);
      });
      sections.push(buildSection("Unattached Live Panes", rows));
    }

    if (filteredHistory.length > 0) {
      const rows = filteredHistory.map(function(h) {
        const badges = [];
        const isLive = h.action === "focus" && h.live_session_id;
        if (isLive) {
          badges.push({ text: "Live", cls: "live" });
        } else if (h.badge) {
          badges.push({ text: h.badge, cls: "" });
        }
        if (h.linked_ticket_id) badges.push({ text: h.linked_ticket_id, cls: "ticket" });
        const displaySessionId = h.session_id || h.agent_session_id || null;
        if (displaySessionId) badges.push({ text: displaySessionId, cls: "session-id", title: "Session ID: " + displaySessionId });
        if (h.closed_age) badges.push({ text: h.closed_age, cls: "" });
        const historyKey = { host_id: h.host_id, title: h.title, closed_at_ms: h.closed_at_ms };
        const activate = isLive
          ? function() { postIpc({ type: "focus_session", session_id: h.live_session_id }); }
          : function() { postAction("reopen_history", historyKey); };
        visibleActions.push(activate);
        return buildRow({
          title: h.title,
          dotClass: isLive ? "dot running" : "dot",
          badges: badges,
          meta: h.subtitle,
          actionLabel: isLive ? "Focus" : "Reopen",
          copySessionId: displaySessionId,
          onActivate: activate,
          onDelete: function() { postAction("delete_history", historyKey); }
        }, flatIdx++);
      });
      sections.push(buildSection("Session History", rows));
    }

    if (sections.length === 0) {
      const empty = document.createElement("div");
      empty.className = "empty";
      empty.textContent = searchQuery
        ? "No sessions match your search."
        : "No sessions recorded in this view yet.";
      contentEl.replaceChildren(empty);
    } else {
      contentEl.replaceChildren.apply(contentEl, sections);
    }
  }

  refreshBtn.addEventListener("click", function() {
    postIpc({ type: "request_refresh", surface: SURFACE });
  });
  const cancelClearAllHold = attachHoldAction(clearAllSessionsBtn, function() {
    postAction("clear_all_sessions", null);
  }, "Clear All Sessions");
  const cancelClearHistoryHold = attachHoldAction(clearHistoryBtn, function() {
    postAction("clear_history", null);
  }, "Clear History");
  closeBtn.addEventListener("click", function() {
    postIpc({ type: "close_surface", surface: SURFACE });
  });
  searchInput.addEventListener("input", function() {
    searchQuery = searchInput.value.trim().toLowerCase();
    selectedIndex = 0;
    render();
  });
  window.addEventListener("keydown", function(e) {
    if (e.target === workspaceSlugInput || e.target === workspaceLabelInput || e.target === folderNameInput || e.target === cmdInput) {
      if (e.key === "Escape") {
        e.target.blur();
      }
      return;
    }
    if (e.key === "Escape") {
      if (searchInput.value) {
        searchInput.value = "";
        searchQuery = "";
        selectedIndex = 0;
        render();
      } else {
        postIpc({ type: "close_surface", surface: SURFACE });
      }
      return;
    }
    if (visibleActions.length === 0) return;
    if (e.key === "ArrowDown" || (e.ctrlKey && e.key === "n")) {
      e.preventDefault();
      selectedIndex = (selectedIndex + 1) % visibleActions.length;
      updateSelectionHighlight();
      const activeRow = contentEl.querySelector('.row[data-flat-idx="' + selectedIndex + '"]');
      if (activeRow) activeRow.scrollIntoView({ block: "nearest" });
    } else if (e.key === "ArrowUp" || (e.ctrlKey && e.key === "p")) {
      e.preventDefault();
      selectedIndex = (selectedIndex - 1 + visibleActions.length) % visibleActions.length;
      updateSelectionHighlight();
      const activeRow = contentEl.querySelector('.row[data-flat-idx="' + selectedIndex + '"]');
      if (activeRow) activeRow.scrollIntoView({ block: "nearest" });
    } else if (e.key === "Enter" && (document.activeElement === searchInput || document.activeElement === document.body)) {
      e.preventDefault();
      const fn = visibleActions[selectedIndex];
      if (fn) fn();
    }
  });

  window.__owoMuxPost = postIpc;
  window.__owoMuxUpdate = function(snapshot) {
    state = snapshot;
    render();
  };

  searchInput.focus();
  postIpc({ type: "ready", surface: SURFACE });
})();
</script>
</body>
</html>
"##;

    TEMPLATE.replace("__CSS_VARS__", &css_vars)
}

/// Renders the interactive multi-Host System Monitor HTML/CSS/JS dashboard for `owo-mux://system-monitor`.
fn render_system_monitor_surface_html(theme: ThemeColors) -> String {
    let css_vars = format_built_in_surface_css_vars(theme);

    const TEMPLATE: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>System Monitor — OwO Mux</title>
<style>
__CSS_VARS__
* { box-sizing: border-box; }
html, body {
  margin: 0; padding: 0; width: 100%; height: 100%;
  background: var(--owo-bg-window); color: var(--owo-text-primary);
  font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", sans-serif;
  font-size: 13px; overflow: hidden;
}
#app { display: flex; flex-direction: column; width: 100%; height: 100%; }
.toolbar {
  flex-shrink: 0; display: flex; align-items: center; justify-content: space-between; gap: 12px;
  padding: 12px 18px; background: var(--owo-bg-panel); border-bottom: 1px solid var(--owo-border-subtle);
}
.toolbar-left, .toolbar-right { display: flex; align-items: center; gap: 10px; min-width: 0; }
.title { font-size: 15px; font-weight: 600; margin: 0; }
.kbd-pill {
  font-size: 11px; font-weight: 600; padding: 2px 7px; border-radius: 5px;
  white-space: nowrap; flex-shrink: 0;
  background: var(--owo-bg-surface-active); border: 1px solid var(--owo-border-accent);
  color: var(--owo-text-primary);
}
.host-bar {
  flex-shrink: 0; display: flex; align-items: center; flex-wrap: wrap; gap: 6px;
  padding: 9px 18px; background: var(--owo-bg-window); border-bottom: 1px solid var(--owo-border-subtle);
}
button {
  background: var(--owo-bg-surface); color: var(--owo-text-primary);
  border: 1px solid var(--owo-border-subtle); border-radius: 6px;
  padding: 5px 10px; font-size: 12px; font-weight: 500; cursor: pointer;
  display: inline-flex; align-items: center; gap: 6px;
}
button:hover { background: var(--owo-bg-surface-hover); border-color: var(--owo-border-accent); }
button.active { background: var(--owo-bg-surface-active); border-color: var(--owo-border-accent); font-weight: 600; }
button.keep-alive-on { color: var(--owo-status-running); border-color: var(--owo-border-accent); }
.dot { width: 7px; height: 7px; border-radius: 50%; flex-shrink: 0; background: var(--owo-text-muted); }
.dot.local { background: var(--owo-border-accent); }
.dot.connected, .dot.running { background: var(--owo-status-running); }
.dot.connecting, .dot.reconnecting, .dot.needs_attention { background: var(--owo-status-attention); }
.dot.disconnected, .dot.error { background: var(--owo-status-error); }
.badge-count {
  font-size: 10px; padding: 1px 5px; border-radius: 999px;
  white-space: nowrap; flex-shrink: 0;
  background: var(--owo-bg-panel); color: var(--owo-text-secondary);
}
.content {
  flex: 1; min-height: 0; overflow-y: auto; padding: 16px 18px;
  display: flex; flex-direction: column; gap: 12px;
}
.banner {
  font-size: 12px; padding: 9px 12px; border-radius: 8px;
  background: var(--owo-bg-surface); border: 1px solid var(--owo-status-error);
  color: var(--owo-status-error);
}
.grid {
  display: grid; grid-template-columns: repeat(2, minmax(280px, 1fr)); gap: 14px;
  align-items: start;
}
@media (max-width: 720px) {
  .grid { grid-template-columns: 1fr; }
}
.col { display: flex; flex-direction: column; gap: 14px; min-width: 0; }
.card {
  background: var(--owo-bg-surface); border: 1px solid var(--owo-border-subtle);
  border-radius: 10px; padding: 14px 16px; display: flex; flex-direction: column; gap: 10px;
}
.card-title {
  font-size: 11px; font-weight: 700; letter-spacing: 0.06em; text-transform: uppercase;
  color: var(--owo-text-muted);
}
.empty-note { font-size: 12px; color: var(--owo-text-muted); }
.gauge { display: flex; flex-direction: column; gap: 5px; }
.gauge-head {
  display: flex; align-items: center; justify-content: space-between; gap: 8px; font-size: 12px;
}
.gauge-label { font-weight: 500; color: var(--owo-text-primary); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.gauge-val { flex-shrink: 0; font-family: var(--owo-font-mono, '0xProto', ui-monospace, "SF Mono", Menlo, monospace); font-size: 11.5px; color: var(--owo-text-secondary); }
.track {
  width: 100%; height: 8px; border-radius: 4px; overflow: hidden;
  background: var(--owo-bg-window); border: 1px solid var(--owo-border-subtle);
}
.track.mini { height: 6px; }
.fill { height: 100%; border-radius: 3px; background: var(--owo-status-running); }
.fill.normal { background: var(--owo-status-running); }
.fill.elevated { background: var(--owo-status-attention); }
.fill.critical { background: var(--owo-status-error); }
.val-normal { color: var(--owo-status-running); }
.val-elevated { color: var(--owo-status-attention); }
.val-critical { color: var(--owo-status-error); }
.cores { display: grid; grid-template-columns: 1fr; gap: 5px; }
.cores.two-col { grid-template-columns: repeat(2, minmax(0, 1fr)); column-gap: 14px; }
.core-row, .proc-row { display: flex; align-items: center; gap: 8px; font-size: 11.5px; }
.core-idx { width: 20px; flex-shrink: 0; text-align: right; color: var(--owo-text-muted); font-family: var(--owo-font-mono, '0xProto', ui-monospace, "SF Mono", Menlo, monospace); }
.core-pct { width: 42px; flex-shrink: 0; text-align: right; color: var(--owo-text-secondary); font-family: var(--owo-font-mono, '0xProto', ui-monospace, "SF Mono", Menlo, monospace); }
.proc-name { width: 132px; flex-shrink: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--owo-text-primary); }
.proc-rss { width: 96px; flex-shrink: 0; text-align: right; color: var(--owo-text-secondary); font-family: var(--owo-font-mono, '0xProto', ui-monospace, "SF Mono", Menlo, monospace); }
.bar-wrap { flex: 1; min-width: 0; }
.pace-row {
  display: flex; align-items: center; justify-content: space-between; gap: 8px;
  padding-top: 4px; font-size: 12px;
}
.keep-alive-row {
  display: flex; align-items: center; justify-content: space-between; gap: 12px;
}
.keep-alive-main { display: flex; flex-direction: column; gap: 3px; min-width: 0; }
.keep-alive-badge { font-size: 14px; font-weight: 600; color: var(--owo-text-secondary); }
.keep-alive-badge.on { color: var(--owo-status-running); }
.keep-alive-sub { font-size: 11.5px; color: var(--owo-text-muted); }
.session-list { display: flex; flex-direction: column; gap: 6px; }
.session-item {
  width: 100%; justify-content: space-between; text-align: left; padding: 7px 10px;
  background: var(--owo-bg-panel); border: 1px solid var(--owo-border-subtle); border-radius: 7px;
}
.session-left { display: flex; align-items: center; gap: 8px; min-width: 0; }
.session-title { font-size: 12px; font-weight: 500; color: var(--owo-text-primary); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.session-cwd { font-size: 11px; color: var(--owo-text-muted); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 220px; }
.footer {
  flex-shrink: 0; display: flex; align-items: center; justify-content: space-between; gap: 12px;
  padding: 7px 18px; background: var(--owo-bg-panel); border-top: 1px solid var(--owo-border-subtle);
  font-size: 11.5px; color: var(--owo-text-muted);
}
</style>
</head>
<body data-owo-surface="system-monitor">
<div id="app">
  <header class="toolbar">
    <div class="toolbar-left">
      <span class="kbd-pill">⌘S</span>
      <h1 class="title">System Monitor</h1>
    </div>
    <div class="toolbar-right">
      <button id="header-keep-alive-btn" type="button">Keep Alive: Off</button>
      <button id="refresh-btn" type="button">Refresh</button>
    </div>
  </header>
  <nav id="host-bar" class="host-bar" aria-label="Hosts"></nav>
  <main id="content" class="content"></main>
  <footer class="footer">
    <span>←→ / Tab Switch Host · Esc Close · 1s live refresh (0 Hz when unfocused)</span>
    <span id="footer-status">Waiting for live state…</span>
  </footer>
</div>
<script>
(function() {
  const SURFACE = "system-monitor";
  const hostBarEl = document.getElementById("host-bar");
  const contentEl = document.getElementById("content");
  const headerKeepAliveBtn = document.getElementById("header-keep-alive-btn");
  const refreshBtn = document.getElementById("refresh-btn");
  const footerStatusEl = document.getElementById("footer-status");

  let latestSnapshot = null;

  function postIpc(msg) {
    if (window.ipc && typeof window.ipc.postMessage === "function") {
      window.ipc.postMessage(JSON.stringify(msg));
    }
  }

  function postAction(name, payload) {
    postIpc({ type: "action", surface: SURFACE, name: name, payload: payload === undefined ? null : payload });
  }

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function makeGaugeBar(percent, level, mini) {
    const track = el("div", mini ? "track mini" : "track");
    const fill = el("div", "fill " + (level || "normal"));
    const clamped = Math.max(0, Math.min(100, Number(percent) || 0));
    fill.style.width = clamped.toFixed(1) + "%";
    track.appendChild(fill);
    return track;
  }

  function makeLabeledGauge(label, valueText, percent, level, colorValue) {
    const wrap = el("div", "gauge");
    const head = el("div", "gauge-head");
    head.appendChild(el("span", "gauge-label", label));
    const valClass = colorValue ? "gauge-val val-" + (level || "normal") : "gauge-val";
    head.appendChild(el("span", valClass, valueText));
    wrap.appendChild(head);
    wrap.appendChild(makeGaugeBar(percent, level, false));
    return wrap;
  }

  function makeCard(title) {
    const card = el("section", "card");
    card.appendChild(el("div", "card-title", title));
    return card;
  }

  function renderHostBar(snapshot) {
    hostBarEl.textContent = "";
    const hosts = Array.isArray(snapshot.hosts) ? snapshot.hosts : [];
    hosts.forEach(function(host) {
      const btn = el("button", host.selected ? "active" : "");
      btn.type = "button";
      btn.setAttribute("data-host-id", host.id);
      btn.appendChild(el("span", "dot " + (host.status || "disconnected")));
      btn.appendChild(el("span", "", host.label || host.id));
      if (host.session_count > 0) {
        btn.appendChild(el("span", "badge-count", host.session_count));
      }
      btn.addEventListener("click", function() {
        postAction("select_host", { host_id: host.id });
      });
      hostBarEl.appendChild(btn);
    });
  }

  function renderCpuCard(metrics) {
    const cpu = metrics.cpu || {};
    const cores = Array.isArray(cpu.per_core) ? cpu.per_core : [];
    const card = makeCard("CPU (" + (cpu.core_count || cores.length) + " cores)");
    const globalPct = Number(cpu.global_percent) || 0;
    card.appendChild(makeLabeledGauge("Total", globalPct.toFixed(1) + "%", globalPct, cpu.global_level, true));

    if (cores.length > 0) {
      const grid = el("div", cores.length > 8 ? "cores two-col" : "cores");
      cores.forEach(function(core) {
        const row = el("div", "core-row");
        row.appendChild(el("span", "core-idx", core.index));
        const barWrap = el("div", "bar-wrap");
        barWrap.appendChild(makeGaugeBar(core.percent, core.level, true));
        row.appendChild(barWrap);
        row.appendChild(el("span", "core-pct", (Number(core.percent) || 0).toFixed(1) + "%"));
        grid.appendChild(row);
      });
      card.appendChild(grid);
    }
    return card;
  }

  function renderMemoryCard(metrics) {
    const mem = metrics.memory || {};
    const card = makeCard("MEMORY");
    const ramPct = Number(mem.ram_percent) || 0;
    const swapPct = Number(mem.swap_percent) || 0;
    card.appendChild(makeLabeledGauge(
      "RAM",
      (mem.ram_used_label || "0B") + " / " + (mem.ram_total_label || "0B") + " (" + ramPct.toFixed(0) + "%)",
      ramPct,
      mem.ram_level,
      false
    ));
    card.appendChild(makeLabeledGauge(
      "SWAP",
      (mem.swap_used_label || "0B") + " / " + (mem.swap_total_label || "0B") + " (" + swapPct.toFixed(0) + "%)",
      swapPct,
      mem.swap_level,
      false
    ));
    return card;
  }

  function renderProcessesCard(metrics) {
    const mem = metrics.memory || {};
    const card = makeCard("MEMORY BY PROCESS (of " + (mem.ram_total_label || "0B") + ")");
    const procs = Array.isArray(metrics.top_processes) ? metrics.top_processes : [];
    if (procs.length === 0) {
      card.appendChild(el("div", "empty-note", "No process memory samples available."));
      return card;
    }
    procs.forEach(function(proc) {
      const row = el("div", "proc-row");
      row.appendChild(el("span", "proc-name", proc.name));
      const barWrap = el("div", "bar-wrap");
      barWrap.appendChild(makeGaugeBar(proc.bar_percent, proc.level, true));
      row.appendChild(barWrap);
      row.appendChild(el("span", "proc-rss", (proc.rss_label || "0B") + " " + (Number(proc.percent) || 0).toFixed(1) + "%"));
      card.appendChild(row);
    });
    return card;
  }

  function renderStorageCard(metrics) {
    const card = makeCard("STORAGE");
    const vols = Array.isArray(metrics.storage) ? metrics.storage : [];
    if (vols.length === 0) {
      card.appendChild(el("div", "empty-note", "No mounted volumes reported."));
      return card;
    }
    vols.forEach(function(vol) {
      const pct = Number(vol.used_percent) || 0;
      card.appendChild(makeLabeledGauge(
        vol.mount_point,
        (vol.used_label || "0B") + " / " + (vol.total_label || "0B") + " (" + pct.toFixed(0) + "%)",
        pct,
        vol.level,
        false
      ));
    });
    return card;
  }

  function renderAgentUsageCard(metrics) {
    const usage = metrics.agent_usage || { state: "missing" };
    const title = usage.state === "available" && usage.stale
      ? "AGENT USAGE (stale " + usage.stale_mins + "m)"
      : "AGENT USAGE";
    const card = makeCard(title);
    if (usage.state === "missing") {
      card.appendChild(el("div", "empty-note", "No usage cached — needs a live Claude session"));
      return card;
    }
    if (usage.state === "unreadable") {
      card.appendChild(el("div", "empty-note", "Usage row unreadable — statusline format changed?"));
      return card;
    }
    const fivePct = Number(usage.five_hour_percent) || 0;
    const sevenPct = Number(usage.seven_day_percent) || 0;
    card.appendChild(makeLabeledGauge("5h Window", fivePct.toFixed(0) + "% \u00b7 \u21ba" + (usage.five_hour_reset || ""), fivePct, usage.five_hour_level, false));
    card.appendChild(makeLabeledGauge("7d Window", sevenPct.toFixed(0) + "% \u00b7 \u21ba" + (usage.seven_day_reset || ""), sevenPct, usage.seven_day_level, false));
    const paceRow = el("div", "pace-row");
    const paceLeft = el("span", "", "Pace ");
    const paceVal = el("strong", "val-" + (usage.pace_level || "normal"), (usage.pace_percent >= 0 ? "+" : "") + usage.pace_percent + "%");
    paceLeft.appendChild(paceVal);
    paceRow.appendChild(paceLeft);
    paceRow.appendChild(el("span", "val-" + (usage.pace_level || "normal"), usage.pace_mood_label || ""));
    card.appendChild(paceRow);
    return card;
  }

  function renderKeepAliveCard(keepAlive) {
    const ka = keepAlive || { enabled: false, headline: "", badge: "Keep Alive: Off" };
    const card = makeCard("KEEP ALIVE");
    const row = el("div", "keep-alive-row");
    const main = el("div", "keep-alive-main");
    main.appendChild(el("div", ka.enabled ? "keep-alive-badge on" : "keep-alive-badge", ka.badge));
    main.appendChild(el("div", "keep-alive-sub", ka.headline));
    row.appendChild(main);
    const btn = el("button", ka.enabled ? "active" : "", ka.enabled ? "Turn Off" : "Turn On");
    btn.type = "button";
    btn.addEventListener("click", function() {
      postAction("toggle_keep_alive");
    });
    row.appendChild(btn);
    card.appendChild(row);
    return card;
  }

  function renderHostSessionsCard(snapshot) {
    const sessions = Array.isArray(snapshot.sessions) ? snapshot.sessions : [];
    const card = makeCard("SESSIONS ON " + String(snapshot.selected_host_id || "local").toUpperCase() + " (" + sessions.length + ")");
    if (sessions.length === 0) {
      card.appendChild(el("div", "empty-note", "No active Sessions on this Host."));
      return card;
    }
    const list = el("div", "session-list");
    sessions.forEach(function(session) {
      const btn = el("button", "session-item");
      btn.type = "button";
      const left = el("div", "session-left");
      left.appendChild(el("span", "dot " + (session.status || "idle")));
      left.appendChild(el("span", "session-title", session.title || ("Session #" + session.id)));
      btn.appendChild(left);
      if (session.working_directory) {
        btn.appendChild(el("span", "session-cwd", session.working_directory));
      }
      btn.addEventListener("click", function() {
        postIpc({ type: "focus_session", session_id: session.id });
      });
      list.appendChild(btn);
    });
    card.appendChild(list);
    return card;
  }

  function render(snapshot) {
    latestSnapshot = snapshot;
    const ka = snapshot.keep_alive || {};
    headerKeepAliveBtn.textContent = ka.badge || "Keep Alive: Off";
    headerKeepAliveBtn.className = ka.enabled ? "keep-alive-on" : "";
    renderHostBar(snapshot);

    contentEl.textContent = "";
    const hostId = snapshot.selected_host_id || "local";
    if (snapshot.metrics) {
      if (snapshot.error) {
        contentEl.appendChild(el("div", "banner", snapshot.error));
      }
      const grid = el("div", "grid");
      const left = el("div", "col");
      left.appendChild(renderCpuCard(snapshot.metrics));
      left.appendChild(renderMemoryCard(snapshot.metrics));
      left.appendChild(renderProcessesCard(snapshot.metrics));
      const right = el("div", "col");
      right.appendChild(renderStorageCard(snapshot.metrics));
      right.appendChild(renderAgentUsageCard(snapshot.metrics));
      right.appendChild(renderKeepAliveCard(snapshot.keep_alive));
      right.appendChild(renderHostSessionsCard(snapshot));
      grid.appendChild(left);
      grid.appendChild(right);
      contentEl.appendChild(grid);
    } else if (snapshot.error) {
      contentEl.appendChild(el("div", "banner", "Unable to collect metrics for `" + hostId + "`: " + snapshot.error));
      contentEl.appendChild(renderKeepAliveCard(snapshot.keep_alive));
      contentEl.appendChild(renderHostSessionsCard(snapshot));
    } else {
      const loadingCard = makeCard("TELEMETRY");
      loadingCard.appendChild(el("div", "empty-note", "Collecting live metrics for `" + hostId + "`\u2026"));
      contentEl.appendChild(loadingCard);
      contentEl.appendChild(renderKeepAliveCard(snapshot.keep_alive));
      contentEl.appendChild(renderHostSessionsCard(snapshot));
    }

    footerStatusEl.textContent = snapshot.loading ? ("Polling " + hostId + "\u2026") : ("Host: " + hostId);
  }

  function cycleHost(forward) {
    if (!latestSnapshot || !Array.isArray(latestSnapshot.hosts) || latestSnapshot.hosts.length <= 1) {
      return;
    }
    const hosts = latestSnapshot.hosts;
    const idx = hosts.findIndex(function(h) { return h.id === latestSnapshot.selected_host_id; });
    const current = idx >= 0 ? idx : 0;
    const next = forward ? (current + 1) % hosts.length : (current === 0 ? hosts.length - 1 : current - 1);
    postAction("select_host", { host_id: hosts[next].id });
  }

  headerKeepAliveBtn.addEventListener("click", function() {
    postAction("toggle_keep_alive");
  });
  refreshBtn.addEventListener("click", function() {
    postAction("refresh");
  });
  window.addEventListener("keydown", function(ev) {
    if (ev.metaKey || ev.ctrlKey || ev.altKey) {
      return;
    }
    if (ev.key === "Escape" && !ev.shiftKey) {
      ev.preventDefault();
      postIpc({ type: "close_surface", surface: SURFACE });
    } else if ((ev.key === "ArrowRight" && !ev.shiftKey) || (ev.key === "Tab" && !ev.shiftKey)) {
      ev.preventDefault();
      cycleHost(true);
    } else if ((ev.key === "ArrowLeft" && !ev.shiftKey) || (ev.key === "Tab" && ev.shiftKey)) {
      ev.preventDefault();
      cycleHost(false);
    }
  });

  window.__owoMuxPost = postIpc;
  window.__owoMuxUpdate = render;
  postIpc({ type: "ready", surface: SURFACE });
})();
</script>
</body>
</html>
"##;

    TEMPLATE.replace("__CSS_VARS__", &css_vars)
}

/// Target opened when clicking an entry in the Left Sidebar `MENUS` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarMenuTarget {
    /// Focuses an open local HTML artifact inside Center Stage.
    ActiveArtifact {
        /// Canonical path to the open local HTML artifact.
        path: PathBuf,
        /// Display title for the artifact.
        title: String,
    },
    /// Launches or focuses a declarative `[mux.apps.<id>]` external desktop application.
    ConfiguredApp {
        /// Validated `[mux.apps.<id>]` table identifier slug.
        app_id: String,
    },
}

impl SidebarMenuTarget {
    /// Returns `true` for ephemeral Center Stage artifact tabs that render a close `×` button.
    pub const fn is_closable_tab(&self) -> bool {
        matches!(self, Self::ActiveArtifact { .. })
    }

    /// Returns `true` when this target refers to the same Center Stage view as `view`.
    pub fn matches_center_view(&self, view: &CenterStageView) -> bool {
        match (self, view) {
            (Self::ActiveArtifact { path: a, .. }, CenterStageView::Artifact { path: b, .. }) => {
                a == b
            }
            _ => false,
        }
    }
}

/// Pure view model for one row in the Left Sidebar ephemeral menu/app section below `SESSIONS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarMenuItem {
    /// Stable GPUI element identifier for this menu row.
    pub id: String,
    /// Concise single-line display label.
    pub label: String,
    /// Compact single-glyph leading icon shared across Expanded and Condensed sidebar modes.
    pub glyph: &'static str,
    /// Plain-English hover tooltip copy.
    pub tooltip: String,
    /// Action target activated on click.
    pub target: SidebarMenuTarget,
    /// `true` when this menu entry matches the active `CenterStageView`.
    pub active: bool,
}

/// Returns `true` when two `CenterStageView` entries represent the same deduplicated Center Stage tab.
fn same_center_tab(left: &CenterStageView, right: &CenterStageView) -> bool {
    match (left, right) {
        (CenterStageView::Artifact { path: a, .. }, CenterStageView::Artifact { path: b, .. }) => {
            a == b
        }
        _ => false,
    }
}

/// Deterministic 64-bit FNV-1a hash producing stable collision-free GPUI element IDs for open artifact tabs.
fn artifact_tab_id_hash(path: &Path) -> u64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = FNV_OFFSET_BASIS;
    for byte in path.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Ordered deduplicated list of ephemeral open Center Stage local HTML artifact tabs (`RULE-024`, `RULE-027`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenCenterTabList {
    tabs: Vec<CenterStageView>,
}

impl OpenCenterTabList {
    /// Creates an empty open-tabs list (zero persistent sidebar menu items).
    pub fn new() -> Self {
        Self { tabs: Vec::new() }
    }

    /// Returns `true` when no ephemeral artifact tabs are open.
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    /// Returns the number of currently open ephemeral Center Stage tabs.
    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    /// Returns the ordered slice of open non-Terminal `CenterStageView` tabs.
    pub fn tabs(&self) -> &[CenterStageView] {
        &self.tabs
    }

    /// Adds an artifact `view` to the open tabs list idempotently (deduplicated by artifact `path`).
    ///
    /// Ignores every non-artifact view (webview Sessions are Sessions, not tabs) and returns `true`
    /// only when a new tab was inserted.
    pub fn open(&mut self, view: CenterStageView) -> bool {
        if view.artifact_path().is_none() {
            return false;
        }
        if let Some(existing) = self.tabs.iter_mut().find(|tab| same_center_tab(tab, &view)) {
            if let (
                CenterStageView::Artifact {
                    title: existing_title,
                    ..
                },
                CenterStageView::Artifact {
                    title: next_title, ..
                },
            ) = (existing, &view)
                && !next_title.trim().is_empty()
            {
                *existing_title = next_title.clone();
            }
            return false;
        }
        self.tabs.push(view);
        true
    }

    /// Removes the tab matching `target`, returning `true` when an open tab was removed.
    pub fn close_target(&mut self, target: &SidebarMenuTarget) -> bool {
        if !target.is_closable_tab() {
            return false;
        }
        let before = self.tabs.len();
        self.tabs.retain(|tab| !target.matches_center_view(tab));
        self.tabs.len() != before
    }

    /// Removes the tab matching `view`, returning `true` when an open tab was removed.
    pub fn close_view(&mut self, view: &CenterStageView) -> bool {
        if view.is_terminal() {
            return false;
        }
        let before = self.tabs.len();
        self.tabs.retain(|tab| !same_center_tab(tab, view));
        self.tabs.len() != before
    }

    /// Removes all open local HTML artifact tabs, returning `true` when at least one tab was removed.
    pub fn close_artifacts(&mut self) -> bool {
        let before = self.tabs.len();
        self.tabs
            .retain(|tab| !matches!(tab, CenterStageView::Artifact { .. }));
        self.tabs.len() != before
    }

    /// Clears every open tab (used on app shutdown).
    pub fn clear(&mut self) {
        self.tabs.clear();
    }
}

/// Converts one non-Terminal `CenterStageView` tab into its `SidebarMenuItem` projection.
fn center_tab_to_sidebar_menu_item(
    tab: &CenterStageView,
    active_center_view: &CenterStageView,
) -> Option<SidebarMenuItem> {
    match tab {
        CenterStageView::Terminal
        | CenterStageView::WebViewSession { .. }
        | CenterStageView::BuiltInWebViewSession { .. } => None,
        CenterStageView::Artifact { path, title } => {
            let display_title = tab.title();
            Some(SidebarMenuItem {
                id: format!("sidebar-menu-artifact-{:016x}", artifact_tab_id_hash(path)),
                label: display_title.clone(),
                glyph: "◧",
                tooltip: format!("Artifact: {display_title} ({})", path.display()),
                target: SidebarMenuTarget::ActiveArtifact {
                    path: path.clone(),
                    title: title.clone(),
                },
                active: active_center_view.artifact_path() == Some(path.as_path()),
            })
        }
    }
}

/// Builds the ordered ephemeral Left Sidebar artifact tabs rendered below `SESSIONS` (`RULE-024`, `RULE-027`).
///
/// Returns an empty `Vec` when no artifact tabs are open and `active_center_view` is
/// `CenterStageView::Terminal`, so the Left Sidebar shows strictly Sessions with zero divider.
pub fn build_sidebar_menu_items(
    open_tabs: &[CenterStageView],
    active_center_view: &CenterStageView,
) -> Vec<SidebarMenuItem> {
    let mut items = Vec::with_capacity(open_tabs.len());
    for tab in open_tabs {
        if let Some(item) = center_tab_to_sidebar_menu_item(tab, active_center_view) {
            items.push(item);
        }
    }
    if !active_center_view.is_terminal()
        && !open_tabs
            .iter()
            .any(|tab| same_center_tab(tab, active_center_view))
        && let Some(item) = center_tab_to_sidebar_menu_item(active_center_view, active_center_view)
    {
        items.push(item);
    }
    items
}

/// Builds Left Sidebar launcher rows for declarative `[mux.apps.<id>]` entries (`RULE-024`, `RULE-027`).
///
/// Returns an empty list when no `[mux.apps.*]` entries are configured so default Sidebar UI stays untouched.
pub fn build_sidebar_app_menu_items(
    configured_apps: &[ConfiguredMuxApp],
    sessions: &[Session],
    active_session_id: Option<SessionId>,
) -> Vec<SidebarMenuItem> {
    configured_apps
        .iter()
        .map(|app| {
            let matched_session_id = find_matching_session_for_configured_app(sessions, app);
            let active = matched_session_id.is_some() && matched_session_id == active_session_id;
            let tooltip = if matched_session_id.is_some() {
                format!("Focus App: {} ({})", app.title, app.id)
            } else {
                format!("Launch App: {} ({})", app.title, app.id)
            };
            SidebarMenuItem {
                id: format!("sidebar-app-{}", app.id),
                label: app.title.clone(),
                glyph: "▸",
                tooltip,
                target: SidebarMenuTarget::ConfiguredApp {
                    app_id: app.id.clone(),
                },
                active,
            }
        })
        .collect()
}

/// Custom macOS URL scheme registered by `OwO Mux.app` (`owo://`).
pub const OWO_URL_SCHEME: &str = "owo";
/// Maximum total byte length accepted for an incoming `owo://room/join` URL.
pub const OWO_ROOM_MAX_URL_BYTES: usize = 2048;
/// Maximum byte length accepted for a DNS hostname in `owo://room/join?host=...`.
pub const OWO_ROOM_MAX_HOST_BYTES: usize = 253;
/// Maximum byte length accepted for a room identifier in `owo://room/join?id=...`.
pub const OWO_ROOM_MAX_ID_BYTES: usize = 128;
/// Maximum byte length accepted for a room secret in `owo://room/join?k=...`.
pub const OWO_ROOM_MAX_KEY_BYTES: usize = 256;
/// Canonical macOS relative path under `$HOME` for `owo-roomd`'s `0600` direct control socket.
pub const OWO_ROOM_SOCKET_RELATIVE_PATH: &str = "Library/Application Support/owo/room/control.sock";

/// Redacting and zeroizing wrapper holding a room join secret `k`.
///
/// `Debug` and `Display` always print `[REDACTED]`, and `Drop` overwrites the backing buffer
/// with volatile zero writes followed by a `SeqCst` compiler fence.
#[derive(Clone)]
pub struct RoomSecret {
    bytes: Vec<u8>,
}

impl RoomSecret {
    /// Wraps a validated room secret string in a zeroizing buffer.
    pub fn new(raw: String) -> Self {
        Self {
            bytes: raw.into_bytes(),
        }
    }

    /// Exposes the secret string strictly for authenticated local IPC forwarding.
    pub fn expose(&self) -> &str {
        std::str::from_utf8(&self.bytes).unwrap_or("")
    }

    /// Returns a UI-safe redacted representation that never reveals secret characters.
    pub fn redacted_preview(&self) -> String {
        format!("[REDACTED] ({} chars)", self.bytes.len())
    }

    /// Returns the byte length of the secret.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Returns `true` when the secret buffer is empty (including after zeroization).
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Overwrites every byte in the backing buffer with zeros and clears the length.
    pub fn zeroize(&mut self) {
        let len = self.bytes.capacity();
        let ptr = self.bytes.as_mut_ptr();
        for idx in 0..len {
            unsafe {
                std::ptr::write_volatile(ptr.add(idx), 0);
            }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        self.bytes.clear();
    }
}

impl Drop for RoomSecret {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl fmt::Debug for RoomSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for RoomSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl PartialEq for RoomSecret {
    fn eq(&self, other: &Self) -> bool {
        if self.bytes.len() != other.bytes.len() {
            return false;
        }
        let mut diff = 0u8;
        for (a, b) in self.bytes.iter().zip(other.bytes.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

impl Eq for RoomSecret {}

/// Parsed and fail-closed validated `owo://room/join?host=...&id=...&k=...` link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwoRoomJoinLink {
    /// Validated lowercase DNS hostname (never an IP literal, scheme, or userinfo).
    pub host: String,
    /// Validated URL-safe room identifier (`[A-Za-z0-9_-]`).
    pub room_id: String,
    /// Redacted and zeroizing room secret `k`.
    pub key: RoomSecret,
}

impl OwoRoomJoinLink {
    /// Returns a safe HTTPS browser fallback URL (`https://<host>/room/<id>`) without leaking `k`.
    pub fn browser_fallback_url(&self) -> String {
        format!("https://{}/room/{}", self.host, self.room_id)
    }
}

/// Returns the default `~/Library/Application Support/owo/room/control.sock` path under `$HOME`.
pub fn default_owo_room_socket_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    default_owo_room_socket_path_from(home.as_deref())
}

/// Resolves `owo-roomd`'s direct control socket path from an explicit `home` directory.
pub fn default_owo_room_socket_path_from(home: Option<&Path>) -> Option<PathBuf> {
    let home = home?;
    let path = home.join(OWO_ROOM_SOCKET_RELATIVE_PATH);
    let len = path.to_str().map(str::len)?;
    (len <= MAX_UNIX_SOCKET_PATH_BYTES).then_some(path)
}

/// Validates a DNS hostname for `owo://room/join?host=...`, rejecting userinfo, schemes, ports,
/// IP literals (IPv4/IPv6/numeric-only), path traversal, and invalid hostname characters.
fn validate_owo_room_host(raw: &str) -> Result<String, CoreError> {
    if raw.is_empty() || raw.len() > OWO_ROOM_MAX_HOST_BYTES {
        return Err(CoreError::InvalidConfig {
            key: "owo_url.host".into(),
            message: format!(
                "invalid room host length (expected 1..={OWO_ROOM_MAX_HOST_BYTES} bytes)"
            ),
        });
    }
    if contains_control_or_backslash(raw)
        || raw.contains('@')
        || raw.contains(':')
        || raw.contains('/')
        || raw.contains('%')
        || raw.contains('[')
        || raw.contains(']')
        || raw.contains("..")
        || raw.starts_with('.')
        || raw.ends_with('.')
    {
        return Err(CoreError::InvalidConfig {
            key: "owo_url.host".into(),
            message: "invalid room host: must be a plain DNS hostname without scheme, userinfo, port, or path".into(),
        });
    }
    if raw.parse::<std::net::IpAddr>().is_ok() {
        return Err(CoreError::InvalidConfig {
            key: "owo_url.host".into(),
            message: "invalid room host: IP literals are not allowed".into(),
        });
    }
    let labels: Vec<&str> = raw.split('.').collect();
    if labels.is_empty() {
        return Err(CoreError::InvalidConfig {
            key: "owo_url.host".into(),
            message: "invalid room host: empty hostname".into(),
        });
    }
    let mut all_numeric_labels = true;
    for label in &labels {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(CoreError::InvalidConfig {
                key: "owo_url.host".into(),
                message: "invalid room host: labels must contain only [A-Za-z0-9-] and cannot start or end with `-`".into(),
            });
        }
        if !label.bytes().all(|b| b.is_ascii_digit()) {
            all_numeric_labels = false;
        }
    }
    let last_label = labels.last().copied().unwrap_or("");
    let looks_numeric_ip = all_numeric_labels
        || last_label.bytes().all(|b| b.is_ascii_digit())
        || (labels.len() == 1
            && (last_label.starts_with("0x") || last_label.starts_with("0X"))
            && last_label.len() > 2
            && last_label[2..].bytes().all(|b| b.is_ascii_hexdigit()));
    if looks_numeric_ip {
        return Err(CoreError::InvalidConfig {
            key: "owo_url.host".into(),
            message: "invalid room host: numeric IP literals are not allowed".into(),
        });
    }
    Ok(raw.to_ascii_lowercase())
}

/// Validates a room identifier (`1..=128` ASCII `[A-Za-z0-9_-]`, no traversal or control chars).
fn validate_owo_room_id(raw: &str) -> Result<String, CoreError> {
    if raw.is_empty()
        || raw.len() > OWO_ROOM_MAX_ID_BYTES
        || raw.contains("..")
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(CoreError::InvalidConfig {
            key: "owo_url.id".into(),
            message: format!(
                "invalid room id (expected 1..={OWO_ROOM_MAX_ID_BYTES} chars of [A-Za-z0-9_-])"
            ),
        });
    }
    Ok(raw.to_string())
}

/// Validates a room secret `k` (`1..=256` ASCII `[A-Za-z0-9_=-]`) without ever echoing `raw` in errors.
fn validate_owo_room_key(raw: &str) -> Result<RoomSecret, CoreError> {
    if raw.is_empty()
        || raw.len() > OWO_ROOM_MAX_KEY_BYTES
        || raw.contains("..")
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'=')
    {
        return Err(CoreError::InvalidConfig {
            key: "owo_url.k".into(),
            message: format!(
                "invalid room key (expected 1..={OWO_ROOM_MAX_KEY_BYTES} chars of [A-Za-z0-9_=-])"
            ),
        });
    }
    Ok(RoomSecret::new(raw.to_string()))
}

/// Pure, fail-closed parser for `owo://room/join?host=<host>&id=<id>&k=<secret>` links.
///
/// Rejects unknown or duplicate query keys, missing required fields, control characters,
/// backslashes, fragments, path traversal, percent-encoding smuggling, oversized inputs,
/// and invalid `host` values (userinfo `@`, schemes, ports, IP literals, invalid hostname chars).
/// Never includes raw `k` in returned errors.
pub fn parse_owo_room_join_url(raw: &str) -> Result<OwoRoomJoinLink, CoreError> {
    if raw.is_empty() || raw.len() > OWO_ROOM_MAX_URL_BYTES {
        return Err(CoreError::InvalidConfig {
            key: "owo_url".into(),
            message: format!(
                "invalid owo:// URL length (expected 1..={OWO_ROOM_MAX_URL_BYTES} bytes)"
            ),
        });
    }
    if contains_control_or_backslash(raw)
        || raw.bytes().any(|b| b.is_ascii_whitespace())
        || raw.contains('#')
        || contains_forbidden_percent_encoding(raw)
    {
        return Err(CoreError::InvalidConfig {
            key: "owo_url".into(),
            message: "invalid owo:// URL: forbidden control, whitespace, fragment, or encoded delimiter characters".into(),
        });
    }
    let Some((scheme, rest)) = raw.split_once("://") else {
        return Err(CoreError::InvalidConfig {
            key: "owo_url".into(),
            message: "invalid owo:// URL: missing scheme separator".into(),
        });
    };
    if !scheme.eq_ignore_ascii_case(OWO_URL_SCHEME) {
        return Err(CoreError::InvalidConfig {
            key: "owo_url".into(),
            message: "invalid owo:// URL: unsupported scheme".into(),
        });
    }
    let Some((authority_and_path, query)) = rest.split_once('?') else {
        return Err(CoreError::InvalidConfig {
            key: "owo_url".into(),
            message: "invalid owo:// URL: missing required query parameters".into(),
        });
    };
    if path_has_traversal_segment(authority_and_path) || authority_and_path != "room/join" {
        return Err(CoreError::InvalidConfig {
            key: "owo_url".into(),
            message: "invalid owo:// URL: expected exact route `owo://room/join`".into(),
        });
    }
    if query.is_empty() || query.contains('?') {
        return Err(CoreError::InvalidConfig {
            key: "owo_url".into(),
            message: "invalid owo:// URL: malformed query string".into(),
        });
    }

    let mut host: Option<String> = None;
    let mut room_id: Option<String> = None;
    let mut key: Option<RoomSecret> = None;

    for pair in query.split('&') {
        if pair.is_empty() {
            return Err(CoreError::InvalidConfig {
                key: "owo_url".into(),
                message: "invalid owo:// URL: empty query parameter".into(),
            });
        }
        let Some((param_key, param_val)) = pair.split_once('=') else {
            return Err(CoreError::InvalidConfig {
                key: "owo_url".into(),
                message: "invalid owo:// URL: malformed query parameter".into(),
            });
        };
        match param_key {
            "host" => {
                if host.is_some() {
                    return Err(CoreError::InvalidConfig {
                        key: "owo_url.host".into(),
                        message: "duplicate `host` query parameter".into(),
                    });
                }
                host = Some(validate_owo_room_host(param_val)?);
            }
            "id" => {
                if room_id.is_some() {
                    return Err(CoreError::InvalidConfig {
                        key: "owo_url.id".into(),
                        message: "duplicate `id` query parameter".into(),
                    });
                }
                room_id = Some(validate_owo_room_id(param_val)?);
            }
            "k" => {
                if key.is_some() {
                    return Err(CoreError::InvalidConfig {
                        key: "owo_url.k".into(),
                        message: "duplicate `k` query parameter".into(),
                    });
                }
                key = Some(validate_owo_room_key(param_val)?);
            }
            _ => {
                return Err(CoreError::InvalidConfig {
                    key: "owo_url".into(),
                    message: "unknown query parameter in owo://room/join URL".into(),
                });
            }
        }
    }

    let host = host.ok_or_else(|| CoreError::InvalidConfig {
        key: "owo_url.host".into(),
        message: "missing required `host` query parameter".into(),
    })?;
    let room_id = room_id.ok_or_else(|| CoreError::InvalidConfig {
        key: "owo_url.id".into(),
        message: "missing required `id` query parameter".into(),
    })?;
    let key = key.ok_or_else(|| CoreError::InvalidConfig {
        key: "owo_url.k".into(),
        message: "missing required `k` query parameter".into(),
    })?;

    Ok(OwoRoomJoinLink { host, room_id, key })
}

#[cfg(test)]
mod room_join_unit_tests {
    use super::*;

    #[test]
    fn room_secret_redacts_debug_and_display_and_zeroizes_backing_buffer() {
        let mut secret = RoomSecret::new("super-secret-room-key-999".to_string());
        assert_eq!(format!("{secret:?}"), "[REDACTED]");
        assert_eq!(format!("{secret}"), "[REDACTED]");
        assert!(!secret.redacted_preview().contains("super-secret"));
        assert_eq!(secret.expose(), "super-secret-room-key-999");

        let ptr = secret.bytes.as_ptr();
        let cap = secret.bytes.capacity();
        assert!(cap >= 25);
        secret.zeroize();
        assert!(secret.is_empty());
        let slice = unsafe { std::slice::from_raw_parts(ptr, cap) };
        assert!(slice.iter().all(|&b| b == 0));
    }

    #[test]
    fn parse_owo_room_join_url_accepts_valid_and_redacts_errors() -> Result<(), CoreError> {
        let parsed = parse_owo_room_join_url(
            "owo://room/join?host=Relay.OwO.Dev&id=room_abc-123&k=AbCdEf_012345=",
        )?;
        assert_eq!(parsed.host, "relay.owo.dev");
        assert_eq!(parsed.room_id, "room_abc-123");
        assert_eq!(parsed.key.expose(), "AbCdEf_012345=");
        assert_eq!(
            parsed.browser_fallback_url(),
            "https://relay.owo.dev/room/room_abc-123"
        );
        assert!(!format!("{parsed:?}").contains("AbCdEf_012345="));

        let err = parse_owo_room_join_url(
            "owo://room/join?host=127.0.0.1&id=room1&k=SENSITIVE_TOKEN_NEVER_LOG",
        );
        let err_msg = match err {
            Ok(_) => return Err(CoreError::backend("test", "expected IP host rejection")),
            Err(err) => err.to_string(),
        };
        assert!(!err_msg.contains("SENSITIVE_TOKEN_NEVER_LOG"));
        Ok(())
    }
}
