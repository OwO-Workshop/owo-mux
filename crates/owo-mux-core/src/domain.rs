use std::fmt;

use crate::agent_detect::DetectedAgentKind;
use crate::error::CoreError;
use crate::owo_ui::{
    MuxBuiltInSurface, OwOUiSurface, OwOUiWebViewTarget, validate_owo_ui_route_path,
};

/// Unique identifier for a Host (`local`, `devbox`, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HostId(String);

impl HostId {
    /// Creates a new Host identifier from any string-like value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns the identifier string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for HostId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Transport kind for a Host capable of running coding agent Sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKind {
    /// The local machine running direct native PTYs.
    Local,
    /// A remote SSH Host (such as `devbox`) reached via `tmux -CC`.
    RemoteSsh {
        /// SSH config host alias passed to `ssh` when attaching to the remote `tmux` server.
        alias: String,
    },
}

/// A machine capable of running coding agent terminals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    /// Unique Host identifier used across config, persistence, and JSON-RPC wire payloads.
    pub id: HostId,
    /// Human-readable Host display name rendered in the Sidebar and Keep Alive popover.
    pub label: String,
    /// Transport mechanism (`Local` PTY vs `RemoteSsh` `tmux -CC`) backing Sessions on this Host.
    pub kind: HostKind,
    /// Whether Sessions on this Host survive closing the local laptop lid (`true` for remote Hosts).
    pub is_lid_safe: bool,
}

impl Host {
    /// Builds a local Host whose Sessions obey macOS hardware clamshell sleep.
    pub fn local(id: HostId, label: impl Into<String>) -> Self {
        Self {
            id,
            label: label.into(),
            kind: HostKind::Local,
            is_lid_safe: false,
        }
    }

    /// Builds a remote SSH Host whose Sessions persist independently when the local lid closes.
    pub fn remote_ssh(id: HostId, label: impl Into<String>, ssh_alias: impl Into<String>) -> Self {
        Self {
            id,
            label: label.into(),
            kind: HostKind::RemoteSsh {
                alias: ssh_alias.into(),
            },
            is_lid_safe: true,
        }
    }
}

/// Unique identifier for a persistent terminal Session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(u64);

impl SessionId {
    /// Wraps a raw numeric identifier.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the underlying numeric identifier.
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "session-{}", self.0)
    }
}

/// Live lifecycle status for a Session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStatus {
    /// Terminal process is actively running and producing or awaiting normal work.
    Running,
    /// Agent or shell signaled it needs human input or review (OSC 7501/9/777/133/BEL or silence).
    NeedsAttention,
    /// Underlying terminal process exited cleanly or was stopped.
    Stopped,
    /// Terminal transport or agent reported an error condition.
    Error,
}

impl SessionStatus {
    /// Lowercase wire identifier used in JSON-RPC and MCP responses.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::NeedsAttention => "needs_attention",
            Self::Stopped => "stopped",
            Self::Error => "error",
        }
    }
}

/// Optional generic status indicator badge rendered alongside a Session in the Sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionIndicator {
    /// No active indicator badge.
    #[default]
    None,
    /// Active recording indicator rendered as a pulsing red corner dot.
    Recording,
}

impl SessionIndicator {
    /// Lowercase wire identifier used in JSON-RPC and MCP responses.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Recording => "recording",
        }
    }
}

/// Maximum character count accepted for a sanitized remote share peer label (`PROG-051`).
pub const MAX_SHARE_PEER_LABEL_CHARS: usize = 32;

/// Active external PTY streaming share state for a Session (`ctl/pty_stream_attach`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SessionShareMode {
    /// No external daemon is attached to this Session's PTY stream.
    #[default]
    None,
    /// Read-only external PTY stream observer (`stdin` is hard-rejected).
    Watch {
        /// Optional bounded, sanitized peer display label (for example `"alice"`).
        peer_label: Option<String>,
    },
    /// Interactive external PTY stream co-driver (`stdin` is forwarded to `write_input`).
    Drive {
        /// Optional bounded, sanitized peer display label (for example `"alice"`).
        peer_label: Option<String>,
    },
}

impl SessionShareMode {
    /// Sanitizes and bounds a raw peer display label for UI chrome by stripping control characters,
    /// collapsing whitespace runs into single ASCII spaces, trimming, and capping at `MAX_SHARE_PEER_LABEL_CHARS`.
    pub fn sanitize_peer_label(raw: &str) -> Option<String> {
        let mut out = String::new();
        let mut pending_space = false;
        let mut count = 0usize;
        for ch in raw.chars() {
            if ch.is_whitespace() {
                if !out.is_empty() {
                    pending_space = true;
                }
                continue;
            }
            if ch.is_control() {
                continue;
            }
            if pending_space {
                if count >= MAX_SHARE_PEER_LABEL_CHARS {
                    break;
                }
                out.push(' ');
                count += 1;
                pending_space = false;
            }
            if count >= MAX_SHARE_PEER_LABEL_CHARS {
                break;
            }
            out.push(ch);
            count += 1;
        }
        let trimmed = out.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    /// Lowercase wire identifier used in JSON-RPC and MCP responses.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Watch { .. } => "watch",
            Self::Drive { .. } => "drive",
        }
    }

    /// Returns the sanitized optional peer display label when shared.
    pub fn peer_label(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Watch { peer_label } | Self::Drive { peer_label } => peer_label.as_deref(),
        }
    }

    /// Formats the canonical Sidebar and Terminal header badge (`SHARED: WATCH [· <peer>]` or `SHARED: DRIVE [· <peer>]`).
    pub fn badge_text(&self) -> Option<String> {
        match self {
            Self::None => None,
            Self::Watch {
                peer_label: Some(peer),
            } => Some(format!("SHARED: WATCH · {peer}")),
            Self::Watch { peer_label: None } => Some("SHARED: WATCH".into()),
            Self::Drive {
                peer_label: Some(peer),
            } => Some(format!("SHARED: DRIVE · {peer}")),
            Self::Drive { peer_label: None } => Some("SHARED: DRIVE".into()),
        }
    }
}

/// Context usage percentage threshold at or above which utilization is classified as `Moderate` (orange; matches the `< 30%` green / `30–59%` orange split).
pub const CONTEXT_USAGE_MODERATE_THRESHOLD_PERCENT: u8 = 30;
/// Context usage percentage threshold at or above which utilization is classified as `High` (red; flags sessions approaching auto-compact at `>= 60%`).
pub const CONTEXT_USAGE_HIGH_THRESHOLD_PERCENT: u8 = 60;

/// Color-coding bucket for a Session's live context window utilization percentage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextUsageLevel {
    /// Below 30% (`0..=29`) — rendered in green (`status_running`).
    Low,
    /// Moderate utilization (`30..=59`) — rendered in orange (`context_warn`).
    Moderate,
    /// High utilization (`60..=100`) — rendered in red (`status_error`).
    High,
}

impl ContextUsageLevel {
    /// Classifies a context window usage percentage (`0..=100`) into `Low`, `Moderate`, or `High`.
    pub const fn from_percent(percent: u8) -> Self {
        if percent < CONTEXT_USAGE_MODERATE_THRESHOLD_PERCENT {
            Self::Low
        } else if percent < CONTEXT_USAGE_HIGH_THRESHOLD_PERCENT {
            Self::Moderate
        } else {
            Self::High
        }
    }
}

/// Number of microdollars in one US cent (`$0.01 = 10_000` microdollars).
const MICRODOLLARS_PER_CENT: u64 = 10_000;
/// Half-cent rounding bias in microdollars for half-up USD cent formatting.
const HALF_CENT_MICRODOLLARS: u64 = 5_000;
/// Number of US cents in one US dollar.
const CENTS_PER_DOLLAR: u64 = 100;

/// Live context window usage, active subagent count, model, token, cost, and quota telemetry reported for a Session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionTelemetry {
    /// Percentage of the agent's context window currently used (`0..=100`), when known.
    pub context_used_percent: Option<u8>,
    /// Count of active subagents currently running under this Session, when known.
    pub active_subagents: Option<u16>,
    /// Concise model display label (for example `"Opus 4.6"` or `"Gemini 2.5 Pro"`), when known.
    pub model_label: Option<String>,
    /// Optional reasoning or effort tier label (for example `"high"` or `"medium"`), when known.
    pub effort_label: Option<String>,
    /// Exact prompt/context token count currently consumed, when known from a structured store.
    pub context_tokens: Option<u64>,
    /// Total context window capacity in tokens for the active model, when known.
    pub context_window: Option<u64>,
    /// Cumulative session cost in exact integer microdollars (`$0.42 == 420_000`), preserving `Eq`.
    pub session_cost_microdollars: Option<u64>,
    /// Human-readable quota pool label associated with this session (for example `"5h pool"`), when known.
    pub quota_pool_label: Option<String>,
}

impl SessionTelemetry {
    /// Returns `true` when every telemetry field is `None`.
    pub const fn is_empty(&self) -> bool {
        self.context_used_percent.is_none()
            && self.active_subagents.is_none()
            && self.model_label.is_none()
            && self.effort_label.is_none()
            && self.context_tokens.is_none()
            && self.context_window.is_none()
            && self.session_cost_microdollars.is_none()
            && self.quota_pool_label.is_none()
    }

    /// Formats `session_cost_microdollars` as rounded US dollars (`"$0.42"`), returning `None` when absent.
    pub fn format_usd(&self) -> Option<String> {
        let microdollars = self.session_cost_microdollars?;
        let cents = microdollars.saturating_add(HALF_CENT_MICRODOLLARS) / MICRODOLLARS_PER_CENT;
        Some(format!(
            "${}.{:02}",
            cents / CENTS_PER_DOLLAR,
            cents % CENTS_PER_DOLLAR
        ))
    }
}

/// Maximum Unicode scalar length allowed for a Sidebar Session folder name (matches bounded single-line Sidebar header width).
pub const MAX_FOLDER_NAME_CHARS: usize = 64;
/// Maximum Unicode scalar length allowed for an external app identifier (`bundle_id` or `app_name`).
pub const MAX_EXTERNAL_APP_IDENTIFIER_CHARS: usize = 256;
/// Maximum Unicode scalar length allowed for a custom external app Sidebar subtitle.
pub const MAX_EXTERNAL_APP_SUBTITLE_CHARS: usize = 160;

/// Returns `true` when `ch` is a shell metacharacter forbidden in external app targets.
const fn is_shell_metacharacter(ch: char) -> bool {
    matches!(
        ch,
        ';' | '|'
            | '&'
            | '$'
            | '`'
            | '('
            | ')'
            | '<'
            | '>'
            | '{'
            | '}'
            | '\\'
            | '"'
            | '\''
            | '*'
            | '?'
            | '~'
            | '!'
    )
}

/// Validates and trims a macOS bundle identifier (`bundle_id`) for an external app target.
pub fn validate_external_app_bundle_id(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidConfig {
            key: "external_app.bundle_id".into(),
            message: "bundle_id cannot be empty".into(),
        });
    }
    if trimmed.starts_with('-') {
        return Err(CoreError::InvalidConfig {
            key: "external_app.bundle_id".into(),
            message: "bundle_id cannot start with '-'".into(),
        });
    }
    let char_count = trimmed.chars().count();
    if char_count > MAX_EXTERNAL_APP_IDENTIFIER_CHARS {
        return Err(CoreError::InvalidConfig {
            key: "external_app.bundle_id".into(),
            message: format!(
                "bundle_id exceeds maximum length of {MAX_EXTERNAL_APP_IDENTIFIER_CHARS} characters"
            ),
        });
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace() || is_shell_metacharacter(ch) || ch == '/')
    {
        return Err(CoreError::InvalidConfig {
            key: "external_app.bundle_id".into(),
            message: "bundle_id contains invalid characters".into(),
        });
    }
    Ok(trimmed.to_string())
}

/// Validates and trims an external desktop application display name (`app_name`).
pub fn validate_external_app_name(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidConfig {
            key: "external_app.app_name".into(),
            message: "app_name cannot be empty".into(),
        });
    }
    if trimmed.starts_with('-') {
        return Err(CoreError::InvalidConfig {
            key: "external_app.app_name".into(),
            message: "app_name cannot start with '-'".into(),
        });
    }
    let char_count = trimmed.chars().count();
    if char_count > MAX_EXTERNAL_APP_IDENTIFIER_CHARS {
        return Err(CoreError::InvalidConfig {
            key: "external_app.app_name".into(),
            message: format!(
                "app_name exceeds maximum length of {MAX_EXTERNAL_APP_IDENTIFIER_CHARS} characters"
            ),
        });
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || is_shell_metacharacter(ch) || ch == '/')
    {
        return Err(CoreError::InvalidConfig {
            key: "external_app.app_name".into(),
            message: "app_name contains invalid characters".into(),
        });
    }
    Ok(trimmed.to_string())
}

/// Validates and normalizes an optional custom Sidebar subtitle, returning `Ok(None)` for blank input.
pub fn validate_external_app_subtitle(raw: &str) -> Result<Option<String>, CoreError> {
    if raw.chars().any(|ch| ch.is_control() && !matches!(ch, '\t')) {
        return Err(CoreError::InvalidConfig {
            key: "external_app.subtitle".into(),
            message: "subtitle cannot contain control characters".into(),
        });
    }
    let collapsed: String = raw
        .chars()
        .map(|ch| if ch == '\t' { ' ' } else { ch })
        .collect();
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_EXTERNAL_APP_SUBTITLE_CHARS {
        return Err(CoreError::InvalidConfig {
            key: "external_app.subtitle".into(),
            message: format!(
                "subtitle exceeds maximum length of {MAX_EXTERNAL_APP_SUBTITLE_CHARS} characters"
            ),
        });
    }
    Ok(Some(trimmed.to_string()))
}

/// Validates and trims an optional per-window discriminator key (`window_key`) for multi-window external apps.
pub fn validate_external_app_window_key(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidConfig {
            key: "external_app.window_key".into(),
            message: "window_key cannot be empty".into(),
        });
    }
    if trimmed.starts_with('-') {
        return Err(CoreError::InvalidConfig {
            key: "external_app.window_key".into(),
            message: "window_key cannot start with '-'".into(),
        });
    }
    if trimmed.chars().count() > MAX_EXTERNAL_APP_IDENTIFIER_CHARS {
        return Err(CoreError::InvalidConfig {
            key: "external_app.window_key".into(),
            message: format!(
                "window_key exceeds maximum length of {MAX_EXTERNAL_APP_IDENTIFIER_CHARS} characters"
            ),
        });
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace() || is_shell_metacharacter(ch) || ch == '/')
    {
        return Err(CoreError::InvalidConfig {
            key: "external_app.window_key".into(),
            message: "window_key contains invalid characters".into(),
        });
    }
    Ok(trimmed.to_string())
}

/// Target metadata identifying an external local desktop application or headless `owo ui` surface tracked as a first-class Sidebar Session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalAppTarget {
    /// macOS bundle identifier (for example `"com.example.tool"`), when provided.
    pub bundle_id: Option<String>,
    /// Desktop application display name (for example `"Preview"`), when provided.
    pub app_name: Option<String>,
    /// Positive OS process identifier (`> 0`), when provided.
    pub pid: Option<u32>,
    /// Headless `owo ui` surface target (`<surface>[/<path>]`), mutually exclusive with native window targets.
    pub surface: Option<OwOUiWebViewTarget>,
    /// Optional custom subtitle rendered under the Sidebar Session card.
    pub subtitle: Option<String>,
    /// Optional per-window discriminator key for multi-window apps sharing the same PID/bundle_id/app_name.
    pub window_key: Option<String>,
}

impl ExternalAppTarget {
    /// Parses `<surface>[/<path>]` fail-closed against the canonical 10-surface allowlist and `validate_owo_ui_route_path`.
    pub fn parse_surface(raw: &str) -> Result<OwOUiWebViewTarget, CoreError> {
        if raw.chars().any(char::is_control) {
            return Err(CoreError::InvalidConfig {
                key: "external_app.surface".into(),
                message: "surface target cannot contain control characters".into(),
            });
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidConfig {
                key: "external_app.surface".into(),
                message: "surface target cannot be empty".into(),
            });
        }
        let (surface_slug, raw_path) = match trimmed.split_once('/') {
            Some((slug, path)) => (slug, Some(path)),
            None => (trimmed, None),
        };
        let surface = (!surface_slug.chars().any(char::is_whitespace))
            .then(|| OwOUiSurface::parse(surface_slug))
            .flatten()
            .ok_or_else(|| CoreError::InvalidConfig {
                key: "external_app.surface".into(),
                message: format!(
                    "unknown surface `{surface_slug}` (expected config, mux, speak, hardware, macros, maker, harness, install, approve, or print)"
                ),
            })?;
        let path = match raw_path {
            Some(path) => Some(validate_owo_ui_route_path(path)?),
            None => None,
        };
        Ok(OwOUiWebViewTarget { surface, path })
    }

    /// Formats a validated `OwOUiWebViewTarget` as its canonical `<surface>[/<path>]` wire string.
    pub fn format_surface_spec(target: &OwOUiWebViewTarget) -> String {
        match &target.path {
            Some(path) => format!("{}/{path}", target.surface.as_str()),
            None => target.surface.as_str().to_string(),
        }
    }

    /// Constructs and strictly validates a native window `ExternalAppTarget`, requiring at least one of `bundle_id`, `app_name`, or positive `pid`.
    pub fn new(
        bundle_id: Option<String>,
        app_name: Option<String>,
        pid: Option<u32>,
        subtitle: Option<String>,
    ) -> Result<Self, CoreError> {
        Self::new_with_surface(bundle_id, app_name, pid, None, subtitle)
    }

    /// Constructs and strictly validates a headless `owo ui` surface `ExternalAppTarget`.
    pub fn from_surface(
        surface: OwOUiWebViewTarget,
        subtitle: Option<String>,
    ) -> Result<Self, CoreError> {
        Self::new_with_surface(None, None, None, Some(surface), subtitle)
    }

    /// Constructs and strictly validates an `ExternalAppTarget`, enforcing mutual exclusion between `surface` and native window targets.
    pub fn new_with_surface(
        bundle_id: Option<String>,
        app_name: Option<String>,
        pid: Option<u32>,
        surface: Option<OwOUiWebViewTarget>,
        subtitle: Option<String>,
    ) -> Result<Self, CoreError> {
        let bundle_id = match bundle_id {
            Some(raw) => Some(validate_external_app_bundle_id(&raw)?),
            None => None,
        };
        let app_name = match app_name {
            Some(raw) => Some(validate_external_app_name(&raw)?),
            None => None,
        };
        if pid == Some(0) {
            return Err(CoreError::InvalidConfig {
                key: "external_app.pid".into(),
                message: "pid must be a positive integer".into(),
            });
        }
        let surface = match surface {
            Some(target) => {
                let path = match target.path.as_deref() {
                    Some(raw) => Some(validate_owo_ui_route_path(raw)?),
                    None => None,
                };
                Some(OwOUiWebViewTarget {
                    surface: target.surface,
                    path,
                })
            }
            None => None,
        };
        let subtitle = match subtitle {
            Some(raw) => validate_external_app_subtitle(&raw)?,
            None => None,
        };
        let has_native = bundle_id.is_some() || app_name.is_some() || pid.is_some();
        if surface.is_some() && has_native {
            return Err(CoreError::InvalidConfig {
                key: "external_app.surface".into(),
                message: "`surface` cannot be combined with `bundle_id`, `app_name`, or `pid`"
                    .into(),
            });
        }
        if surface.is_none() && !has_native {
            return Err(CoreError::InvalidConfig {
                key: "external_app".into(),
                message:
                    "specify either `surface` or at least one of `bundle_id`, `app_name`, or `pid`"
                        .into(),
            });
        }
        Ok(Self {
            bundle_id,
            app_name,
            pid,
            surface,
            subtitle,
            window_key: None,
        })
    }

    /// Attaches and strictly validates an optional per-window discriminator key (`window_key`), rejecting combinations with headless `surface` targets.
    pub fn with_window_key(mut self, window_key: Option<String>) -> Result<Self, CoreError> {
        let validated = match window_key {
            Some(raw) => Some(validate_external_app_window_key(&raw)?),
            None => None,
        };
        if self.surface.is_some() && validated.is_some() {
            return Err(CoreError::InvalidConfig {
                key: "external_app.surface".into(),
                message:
                    "`surface` cannot be combined with `bundle_id`, `app_name`, `pid`, or `window_key`"
                        .into(),
            });
        }
        self.window_key = validated;
        Ok(self)
    }

    /// Returns `true` when this target routes focus to an in-app `owo ui` webview surface rather than a native OS window.
    pub const fn is_headless_surface(&self) -> bool {
        self.surface.is_some()
    }

    /// Re-validates all fields of this target, returning a normalized copy.
    pub fn validated(&self) -> Result<Self, CoreError> {
        Self::new_with_surface(
            self.bundle_id.clone(),
            self.app_name.clone(),
            self.pid,
            self.surface.clone(),
            self.subtitle.clone(),
        )?
        .with_window_key(self.window_key.clone())
    }
}

/// Maps `\r`/`\n`/`\t` to spaces, strips other control characters, skips leading whitespace, caps length at `MAX_FOLDER_NAME_CHARS`, and trims a Sidebar folder name (`RULE-027`).
pub(crate) fn sanitize_folder_name(raw: &str) -> String {
    let mut output = String::with_capacity(raw.len().min(MAX_FOLDER_NAME_CHARS));
    let mut count = 0usize;
    for ch in raw.chars() {
        if count >= MAX_FOLDER_NAME_CHARS {
            break;
        }
        let mapped = match ch {
            '\r' | '\n' | '\t' => ' ',
            c if c.is_control() => continue,
            c => c,
        };
        if output.is_empty() && mapped.is_whitespace() {
            continue;
        }
        output.push(mapped);
        count += 1;
    }
    output.trim_end().to_string()
}

/// A collapsible Sidebar folder grouping related terminal Sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFolder {
    /// Stable unique identifier persisted in `sessions.json` (for example `folder-1`).
    pub id: String,
    /// User-visible folder name rendered in the Sidebar folder header.
    pub name: String,
    /// Whether child Sessions assigned to this folder are currently collapsed in the Sidebar.
    pub collapsed: bool,
}

/// A single persistent terminal process running on a Host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Unique monotonic identifier for this Session within the current app run.
    pub id: SessionId,
    /// User-visible Session title shown in the Sidebar row and Terminal header.
    pub title: String,
    /// Identifier of the Host executing this Session.
    pub host_id: HostId,
    /// Latest known working directory reported via spawn args, OSC 7, or Host cwd probe.
    pub working_directory: Option<String>,
    /// Current detected lifecycle status driving status dots and Buddy pose animations.
    pub status: SessionStatus,
    /// Generic Sidebar corner indicator badge (`None` or `Recording`).
    pub indicator: SessionIndicator,
    /// Active external PTY streaming share state (`None`, `Watch`, or `Drive`).
    pub share_mode: SessionShareMode,
    /// Latest backend or spawn error message retained while `status == SessionStatus::Error` (`None` otherwise).
    pub error_message: Option<String>,
    /// Identifier of the animated Buddy paired 1-to-1 with this Session.
    pub buddy_id: BuddyId,
    /// Linked GitHub Ticket identifier if this Session was dispatched from or attached to a Ticket.
    pub linked_ticket_id: Option<TicketId>,
    /// True when `NeedsAttention` fired while this Session was unfocused and has not yet been acknowledged.
    pub unread_attention: bool,
    /// Live context window usage % and active subagent count scraped from OSC 7501 or terminal footers.
    pub telemetry: SessionTelemetry,
    /// Live coding agent detected for this Session via multi-signal classification.
    pub detected_agent: DetectedAgentKind,
    /// Coding agent's own session or conversation ID (e.g. Claude `session_id`, Antigravity `conversation_id`, Codex rollout ID), when known.
    pub agent_session_id: Option<String>,
    /// Configured `[agents.<id>]` profile identifier that launched this Session, if any.
    pub agent_profile: Option<String>,
    /// Optional Sidebar folder identifier grouping this Session (`None` means root level).
    pub folder_id: Option<String>,
    /// Optional external desktop app target tracked without a PTY/tmux backend or adopted over an existing PTY.
    pub external_app: Option<ExternalAppTarget>,
    /// Original terminal title saved when an existing PTY Session is adopted in-place by an external app.
    pub adopted_prior_title: Option<String>,
    /// True once the user explicitly renamed this Session; every auto-title path leaves `title` alone until cleared.
    pub user_named: bool,
    /// `owo ui` surface this Session shows in a `WKWebView` instead of a PTY (`None` for terminal and app Sessions).
    pub webview: Option<OwOUiWebViewTarget>,
    /// Built-in in-app `owo-mux://` surface this Session shows in a `WKWebView` instead of a PTY (`None` for other Sessions).
    pub built_in_webview: Option<MuxBuiltInSurface>,
    /// True when this Session is the dedicated OwO Helper session with purple chrome and trusted MCP routing.
    pub is_helper: bool,
    /// True only once the underlying PTY process has actually exited (`SessionOutputEvent::Exited`).
    pub pty_exited: bool,
}

impl Session {
    /// Maximum Unicode scalar length accepted for a Browser session navigation URL or local path (`PROG-051`).
    pub const MAX_BROWSER_URL_CHARS: usize = 4_096;

    /// Returns `true` when this Session is a webview Session (`owo-ui://` or built-in `owo-mux://`) with no PTY behind it.
    pub const fn is_webview(&self) -> bool {
        self.webview.is_some() || self.built_in_webview.is_some()
    }

    /// Returns `true` when this Session is a unified Browser (`WKWebView`) primitive rather than a PTY Terminal.
    pub const fn is_browser_session(&self) -> bool {
        self.is_webview()
    }

    /// Returns the canonical session primitive wire label (`"browser"` or `"terminal"`).
    pub const fn session_primitive_str(&self) -> &'static str {
        if self.is_browser_session() {
            "browser"
        } else {
            "terminal"
        }
    }

    /// Validates a `browser.navigate` target URL or local artifact/WASM path fail-closed (`PROG-064`).
    ///
    /// Permits `http://`, `https://`, `owo-ui://`, `owo-mux://`, `owo-artifact://`, `about:blank`,
    /// or a local filesystem path starting with `/` or `~/` without `..` traversal segments.
    /// Rejects `javascript:`, `data:`, `file:`, `vbscript:`, `blob:`, control characters, and oversized inputs.
    pub fn validate_browser_url(raw: &str) -> Result<String, CoreError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidConfig {
                key: "browser.url".into(),
                message: "browser url cannot be empty".into(),
            });
        }
        if trimmed.chars().count() > Self::MAX_BROWSER_URL_CHARS {
            return Err(CoreError::InvalidConfig {
                key: "browser.url".into(),
                message: format!(
                    "browser url exceeds maximum length of {} characters",
                    Self::MAX_BROWSER_URL_CHARS
                ),
            });
        }
        if trimmed.chars().any(char::is_control) {
            return Err(CoreError::InvalidConfig {
                key: "browser.url".into(),
                message: "browser url cannot contain control characters".into(),
            });
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower == "about:blank" {
            return Ok("about:blank".into());
        }
        let allowed_scheme = lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("owo-ui://")
            || lower.starts_with("owo-mux://")
            || lower.starts_with("owo-artifact://");
        if allowed_scheme {
            let after_scheme = trimmed.split_once("://").map_or("", |(_, rest)| rest);
            if after_scheme.is_empty() {
                return Err(CoreError::InvalidConfig {
                    key: "browser.url".into(),
                    message: "browser url is missing host or path after scheme".into(),
                });
            }
            return Ok(trimmed.to_string());
        }
        if trimmed.starts_with('/') || trimmed.starts_with("~/") {
            if trimmed.split('/').any(|seg| seg == "..") {
                return Err(CoreError::InvalidConfig {
                    key: "browser.url".into(),
                    message: "local browser path cannot contain `..` traversal segments".into(),
                });
            }
            return Ok(trimmed.to_string());
        }
        Err(CoreError::InvalidConfig {
            key: "browser.url".into(),
            message: "unsupported browser url scheme (expected http://, https://, owo-ui://, owo-mux://, owo-artifact://, about:blank, or an absolute/tilde local path)".into(),
        })
    }

    /// Returns `true` when this Session tracks an external local desktop application (standalone or adopted).
    pub const fn is_external_app(&self) -> bool {
        self.external_app.is_some()
    }

    /// Returns `true` when this Session is an existing PTY Session adopted in-place by an external desktop app.
    pub const fn is_adopted_external_app(&self) -> bool {
        self.external_app.is_some() && self.adopted_prior_title.is_some()
    }
}

/// Unique identifier for a dockable Panel inside the OwO Mux window.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PanelId(String);

impl PanelId {
    /// Creates a new Panel identifier.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns the identifier string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Canonical layout slot for a modular Panel inside the OwO Mux window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PanelSlot {
    /// Left-hand Sessions and Keep Alive navigation rail.
    Sidebar,
    /// Inline animated Buddy sprites displayed alongside Sidebar Session rows.
    BuddiesSliver,
    /// Primary GPU-rendered terminal viewport occupying the center column.
    Terminal,
    /// Tickets tab inside the unified collapsible right-hand drawer.
    Tickets,
    /// Artifacts (`WKWebView`) tab inside the unified collapsible right-hand drawer.
    Artifact,
    /// Opt-in read-only `OwO Speak` encrypted Transcripts tab inside the unified right-hand drawer.
    Transcripts,
}

impl PanelSlot {
    /// Lowercase wire identifier used in JSON-RPC and MCP responses.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sidebar => "sidebar",
            Self::BuddiesSliver => "buddies_sliver",
            Self::Terminal => "terminal",
            Self::Tickets => "tickets",
            Self::Artifact => "artifact",
            Self::Transcripts => "transcripts",
        }
    }
}

/// Active tab inside the unified collapsible right-hand drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RightDrawerTab {
    /// GitHub Issues list, filter controls, and worktree Dispatch launcher.
    Tickets,
    /// Docked `WKWebView` viewer for URLs, local HTML/CSS/SVG, and WASM modules.
    Artifact,
    /// Opt-in read-only `OwO Speak` encrypted Transcripts viewer over local `AF_UNIX` IPC.
    Transcripts,
}

impl RightDrawerTab {
    /// Maps this right-drawer tab to its backward-compatible `PanelSlot`.
    pub const fn panel_slot(self) -> PanelSlot {
        match self {
            Self::Tickets => PanelSlot::Tickets,
            Self::Artifact => PanelSlot::Artifact,
            Self::Transcripts => PanelSlot::Transcripts,
        }
    }

    /// Human-readable tab label rendered in the right-drawer switcher and Sidebar toggle.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tickets => "Tickets",
            Self::Artifact => "Artifacts",
            Self::Transcripts => "Dictation",
        }
    }
}

/// A modular, dockable UI region inside the OwO Mux window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Panel {
    /// Stable string identifier serialized in `list_panels` and layout commands.
    pub id: PanelId,
    /// Canonical layout slot represented by this Panel.
    pub slot: PanelSlot,
    /// Human-readable Panel heading displayed in UI chrome.
    pub title: String,
    /// Whether this Panel is currently visible in the cockpit layout.
    pub visible: bool,
}

/// Unique identifier for an animated pixel-art Buddy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BuddyId(u64);

impl BuddyId {
    /// Wraps a raw numeric identifier.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
}

/// Canonical OwO Standard Buddy character species (`pincer`, `owo_bot`, `neko`, `clack`, `pip`, `hex`, `spark`, `wisp`).
pub type BuddySpecies = crate::icon_packs::StandardBuddy;

/// The animated 2-color OwO pixel-art Buddy representing a single Session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Buddy {
    /// Unique identifier for this Buddy paired with its Session.
    pub id: BuddyId,
    /// Identifier of the owning Session whose status drives this Buddy's pose.
    pub session_id: SessionId,
    /// Default OwO Standard character species assigned to this Buddy.
    pub species: BuddySpecies,
    /// Optional short status note set by an agent via MCP `set_buddy_note`.
    pub note: Option<String>,
}

/// Unique identifier for a tracked Ticket (for example `owner/repo#11`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TicketId(String);

impl TicketId {
    /// Creates a new Ticket identifier.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns the identifier string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TicketId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Grouping state for a Ticket inside the right-hand Tickets Panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketState {
    /// Open Ticket with zero open blockers, ready to be dispatched to an agent.
    Frontier,
    /// Open Ticket currently linked to an active coding agent Session.
    Active,
    /// Open Ticket blocked by one or more still-open dependency Tickets.
    Blocked,
    /// Closed Ticket no longer requiring work.
    Closed,
}

impl TicketState {
    /// Lowercase wire identifier used in JSON-RPC and MCP responses.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Frontier => "frontier",
            Self::Active => "active",
            Self::Blocked => "blocked",
            Self::Closed => "closed",
        }
    }
}

/// A tracked unit of work shown in the Tickets Panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticket {
    /// Canonical Ticket identifier (`owner/repo#number`).
    pub id: TicketId,
    /// GitHub issue number within `repository`.
    pub number: u64,
    /// Repository slug (`owner/repo`) owning this Ticket.
    pub repository: String,
    /// Issue title displayed in the Tickets Panel list.
    pub title: String,
    /// Computed workflow bucket (`Frontier`, `Active`, `Blocked`, or `Closed`).
    pub state: TicketState,
    /// Active Session currently linked to this Ticket, if any.
    pub linked_session_id: Option<SessionId>,
}

/// Unique identifier for a reviewable Artifact.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ArtifactId(String);

impl ArtifactId {
    /// Creates a new Artifact identifier.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

/// Backing resource of an Artifact rendered inside an Artifact Panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactTarget {
    /// Live `http://` or `https://` URL loaded directly in `WKWebView`.
    Url(String),
    /// Single local HTML file served over a loopback HTTP server.
    LocalHtmlFile(String),
    /// Local directory containing `index.html` and static assets served over loopback HTTP.
    LocalHtmlDirectory(String),
    /// Local Rust → WASM module bundle directory served with hot-reload over loopback HTTP.
    WasmModuleDirectory(String),
}

/// A reviewable output produced by a coding agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    /// Unique identifier for this Artifact.
    pub id: ArtifactId,
    /// Display title shown in the Artifacts tab header.
    pub title: String,
    /// Backing URL, local HTML path, or WASM bundle directory to render.
    pub target: ArtifactTarget,
}

/// Current state of the workspace Keep Alive toggle and local power environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeepAliveState {
    /// True when the user has enabled the local macOS sleep assertion.
    pub enabled: bool,
    /// True when the local Mac is currently connected to AC wall power.
    pub on_ac_power: bool,
    /// True when at least one external display is attached (enabling macOS closed-lid clamshell mode).
    pub external_display_connected: bool,
}
