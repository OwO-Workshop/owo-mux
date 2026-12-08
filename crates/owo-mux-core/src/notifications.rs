//! Pure-Rust toast notification queue, deduplication, auto-dismiss deadlines, and Bell chime seam.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::control::{ControlError, session_id_to_json};
use crate::domain::{Session, SessionId, SessionStatus};
use crate::json::JsonValue;
use crate::settings::{NotificationSettings, clamp_toast_auto_dismiss_secs};
use crate::theme::ThemeColors;

/// Maximum number of bottom-right toast cards displayed simultaneously before evicting the oldest (`PROG-051`).
pub const MAX_VISIBLE_TOASTS: usize = 4;
/// Maximum character length preserved for a toast heading (`PROG-051`).
pub const MAX_TOAST_TITLE_CHARS: usize = 120;
/// Maximum character length preserved for an optional toast body line (`PROG-051`).
pub const MAX_TOAST_BODY_CHARS: usize = 400;
/// Maximum character length preserved for an optional toast action button label (`PROG-051`).
pub const MAX_TOAST_ACTION_LABEL_CHARS: usize = 32;
/// Milliseconds per second used when converting `auto_dismiss_secs` into deadline timestamps (`PROG-051`).
pub const TOAST_MS_PER_SECOND: u64 = 1_000;

/// Unique monotonic identifier assigned to each live toast notification card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ToastId(u64);

impl ToastId {
    /// Creates a `ToastId` from its numeric identifier.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the underlying numeric identifier.
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl fmt::Display for ToastId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "toast-{}", self.0)
    }
}

/// Visual and behavioral category for a cockpit toast notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToastKind {
    /// Neutral informational toast (for example saved state or remote Host connected).
    Info,
    /// Unfocused Session waiting for user input; supports click-to-focus and Bell chime.
    NeedsAttention,
    /// Runtime, SSH Host, or persistence error; supports optional `"Configure"` Settings button.
    Error,
    /// Positive completion alert such as a closed/completed Ticket; supports Bell chime.
    Success,
}

impl ToastKind {
    /// Canonical ordered list of all toast categories for Settings color editors.
    pub const ALL: [Self; 4] = [Self::Info, Self::NeedsAttention, Self::Error, Self::Success];

    /// Stable lowercase wire identifier used in MCP, CLI, and JSON payloads.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::NeedsAttention => "attention",
            Self::Error => "error",
            Self::Success => "success",
        }
    }

    /// Short human-readable category label displayed in badges and Settings rows.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Info => "Info",
            Self::NeedsAttention => "Needs Attention",
            Self::Error => "Error",
            Self::Success => "Success / Done",
        }
    }

    /// Returns `true` when this category should ring the Bell chime when `bell_enabled` is `true`.
    pub const fn triggers_bell(self) -> bool {
        matches!(self, Self::NeedsAttention | Self::Success)
    }

    /// Parses a case-insensitive wire name (`info`, `attention`/`needs_attention`, `error`, `success`/`done`).
    pub fn parse(tool: &str, raw: &str) -> Result<Self, ControlError> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "info" => Ok(Self::Info),
            "attention" | "needs_attention" => Ok(Self::NeedsAttention),
            "error" => Ok(Self::Error),
            "success" | "done" => Ok(Self::Success),
            _ => Err(ControlError::InvalidParams {
                tool: tool.into(),
                message: format!(
                    "unknown toast kind `{raw}` (expected info, attention, error, or success)"
                ),
            }),
        }
    }
}

/// Returns `true` when `settings` permits notifications for `kind` (`RULE-027`).
pub const fn notification_category_enabled(
    settings: &NotificationSettings,
    kind: ToastKind,
) -> bool {
    match kind {
        ToastKind::NeedsAttention => settings.notify_on_attention,
        ToastKind::Error => settings.notify_on_error,
        ToastKind::Info | ToastKind::Success => settings.notify_on_info,
    }
}

/// Resolves the live 24-bit RGB accent color for `kind`, honoring any custom hex override in `settings` (`RULE-027`).
pub const fn resolve_toast_accent_color(
    settings: &NotificationSettings,
    kind: ToastKind,
    colors: ThemeColors,
) -> u32 {
    let custom = match kind {
        ToastKind::Info => settings.toast_info_color,
        ToastKind::NeedsAttention => settings.toast_attention_color,
        ToastKind::Error => settings.toast_error_color,
        ToastKind::Success => settings.toast_success_color,
    };
    match custom {
        Some(rgb) => rgb & 0x00FF_FFFF,
        None => match kind {
            ToastKind::Info => colors.border_accent,
            ToastKind::NeedsAttention => colors.status_attention,
            ToastKind::Error => colors.status_error,
            ToastKind::Success => colors.status_running,
        },
    }
}

/// Optional target action attached to a toast card's action button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToastAction {
    /// Focus the referenced Session immediately.
    FocusSession(SessionId),
    /// Open Settings in the `mux` webview Session (for example `"Configure"` on Host errors).
    OpenSettings,
    /// Micro-Approval to disable lid-close sleep on battery via the macOS admin prompt (`#351`).
    ApproveLidSleepOverride,
    /// Micro-Approval writing only the shared harness `statusLine` key into the agent's user settings (`#371`).
    EnableStatusLine,
    /// Sends `/rename <title>` into a `/rename`-capable agent Session to sync its conversation name (`#521`).
    SendRenameSlashCommand {
        /// Target Session receiving the `/rename` command.
        session_id: SessionId,
        /// Sanitized session title to send after `/rename `.
        title: String,
    },
}

impl ToastAction {
    /// Stable lowercase wire name serialized in MCP/CLI responses.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::FocusSession(_) => "focus_session",
            Self::OpenSettings => "open_settings",
            Self::ApproveLidSleepOverride => "approve_lid_sleep_override",
            Self::EnableStatusLine => "enable_status_line",
            Self::SendRenameSlashCommand { .. } => "send_rename_slash_command",
        }
    }
}

/// Clickable button rendered inside a toast card alongside the message body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastActionButton {
    /// Short button copy displayed to the user (for example `"Configure"`).
    pub label: String,
    /// Typed action routed by `CockpitShell` when clicked.
    pub action: ToastAction,
}

impl ToastActionButton {
    /// Constructs a bounded action button with `label` and `action`.
    pub fn new(label: impl Into<String>, action: ToastAction) -> Self {
        Self {
            label: truncate_single_line(&label.into(), MAX_TOAST_ACTION_LABEL_CHARS),
            action,
        }
    }

    /// Standard `"Configure"` button for Host errors that opens Settings (`RULE-027`).
    pub fn configure_settings() -> Self {
        Self::new("Configure", ToastAction::OpenSettings)
    }
}

/// Input specification used to enqueue a toast and optionally ring the Bell chime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastRequest {
    /// Notification severity/category.
    pub kind: ToastKind,
    /// Primary toast headline.
    pub title: String,
    /// Optional secondary detail line.
    pub body: Option<String>,
    /// Optional target Session focused when the toast body is clicked.
    pub session_id: Option<SessionId>,
    /// Optional explicit action button rendered inside the toast card.
    pub action: Option<ToastActionButton>,
    /// Optional deduplication key updating an active matching toast in place instead of stacking duplicates.
    pub dedupe_key: Option<String>,
}

impl ToastRequest {
    /// Creates a basic toast request with `kind` and `title`.
    pub fn new(kind: ToastKind, title: impl Into<String>) -> Self {
        Self {
            kind,
            title: title.into(),
            body: None,
            session_id: None,
            action: None,
            dedupe_key: None,
        }
    }

    /// Creates a deduplicated unfocused `NeedsAttention` toast targeting `session_id` (`RULE-027`).
    pub fn needs_attention(
        session_id: SessionId,
        session_title: &str,
        context_subtitle: Option<String>,
    ) -> Self {
        let trimmed_title = session_title.trim();
        let headline = if trimmed_title.is_empty() {
            format!("Session {} needs attention", session_id.raw())
        } else {
            format!("{trimmed_title} needs attention")
        };
        let body = context_subtitle
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty());
        Self {
            kind: ToastKind::NeedsAttention,
            title: headline,
            body,
            session_id: Some(session_id),
            action: None,
            dedupe_key: Some(attention_dedupe_key(session_id)),
        }
    }

    /// Attaches an optional detail body to this request.
    pub fn with_body(mut self, body: impl Into<String>) -> Self {
        let text = body.into();
        let trimmed = text.trim();
        self.body = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        self
    }

    /// Associates a Session to focus when the toast body is clicked.
    pub const fn with_session_id(mut self, session_id: SessionId) -> Self {
        self.session_id = Some(session_id);
        self
    }

    /// Attaches a clickable action button (such as `"Configure"`) to this toast.
    pub fn with_action(mut self, action: ToastActionButton) -> Self {
        self.action = Some(action);
        self
    }

    /// Attaches a deduplication key so repeated alerts update in place.
    pub fn with_dedupe_key(mut self, key: impl Into<String>) -> Self {
        self.dedupe_key = Some(key.into());
        self
    }
}

/// Active bottom-right toast item tracked by `ToastCenter`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    /// Unique monotonic toast identifier.
    pub id: ToastId,
    /// Visual and Bell category.
    pub kind: ToastKind,
    /// Bounded headline displayed at the top of the card.
    pub title: String,
    /// Optional bounded secondary detail line.
    pub body: Option<String>,
    /// Optional target Session focused when clicking the toast body.
    pub session_id: Option<SessionId>,
    /// Optional action button displayed below the body.
    pub action: Option<ToastActionButton>,
    /// Optional deduplication key.
    pub dedupe_key: Option<String>,
    /// Monotonic millisecond timestamp when this toast was created or last refreshed.
    pub created_at_ms: u64,
    /// Monotonic millisecond expiration deadline when `auto_dismiss` is enabled (`None` for click-to-dismiss).
    pub expires_at_ms: Option<u64>,
}

/// Result returned by `ToastCenter::push` describing visual enqueue and Bell playback outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToastPushOutcome {
    /// Identifier of the created or updated toast, if shown.
    pub toast_id: Option<ToastId>,
    /// `true` when a toast card is now visible in the stack.
    pub shown: bool,
    /// `true` when the visual toast was suppressed by `toast_enabled == false` or its category toggle.
    pub suppressed_toast: bool,
    /// `true` when `BellPlayer::play_bell` was triggered for this alert.
    pub bell_played: bool,
}

/// Routing decision returned when the user clicks a toast body or its action button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToastClickOutcome {
    /// Toast was dismissed with no additional navigation side effect.
    DismissedOnly,
    /// Focus the referenced Session immediately.
    FocusSession(SessionId),
    /// Open Settings in the `mux` webview Session.
    OpenSettings,
    /// Run the admin-authorized lid-close sleep override the user just approved.
    ApproveLidSleepOverride,
    /// Write the harness `statusLine` into the agent's user settings the user just approved.
    EnableStatusLine,
    /// Send `/rename <title>` into a `/rename`-capable agent Session.
    SendRenameSlashCommand {
        /// Target Session receiving the `/rename` command.
        session_id: SessionId,
        /// Sanitized session title to send after `/rename `.
        title: String,
    },
}

/// Testable seam for playing a non-blocking system alert chime (`PROG-038`).
pub trait BellPlayer {
    /// Plays one lightweight non-blocking alert sound for `kind`.
    fn play_bell(&mut self, kind: ToastKind);
}

/// In-memory `BellPlayer` double that records bell triggers without emitting audio (`PROG-039`, `PROG-045`).
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Clone, Default)]
pub struct SimBellPlayer {
    played: Vec<ToastKind>,
}

#[cfg(any(test, feature = "sim"))]
impl SimBellPlayer {
    /// Creates an empty recording `SimBellPlayer`.
    pub fn new() -> Self {
        Self { played: Vec::new() }
    }

    /// Returns every `ToastKind` that triggered `play_bell`, in order.
    pub fn played_kinds(&self) -> &[ToastKind] {
        &self.played
    }

    /// Clears recorded bell triggers.
    pub fn clear(&mut self) {
        self.played.clear();
    }
}

#[cfg(any(test, feature = "sim"))]
impl BellPlayer for SimBellPlayer {
    fn play_bell(&mut self, kind: ToastKind) {
        self.played.push(kind);
    }
}

/// Pure-Rust manager for the bottom-right toast stack, deduplication, auto-dismiss deadlines, and Session attention transitions.
#[derive(Debug, Clone, Default)]
pub struct ToastCenter {
    next_id: u64,
    toasts: Vec<Toast>,
    tracked_unread_attention: BTreeSet<SessionId>,
}

impl ToastCenter {
    /// Creates an empty `ToastCenter` with no active toasts and zero scheduled deadlines.
    pub fn new() -> Self {
        Self {
            next_id: 1,
            toasts: Vec::new(),
            tracked_unread_attention: BTreeSet::new(),
        }
    }

    /// Returns currently visible toasts ordered oldest-first (newest rendered at the bottom of the stack).
    pub fn toasts(&self) -> &[Toast] {
        &self.toasts
    }

    /// Looks up an active toast by `id`.
    pub fn get(&self, id: ToastId) -> Option<&Toast> {
        self.toasts.iter().find(|toast| toast.id == id)
    }

    /// Enqueues or deduplicates a toast according to `settings` and triggers `bell` when eligible.
    pub fn push<B: BellPlayer>(
        &mut self,
        request: ToastRequest,
        settings: &NotificationSettings,
        now_ms: u64,
        bell: &mut B,
    ) -> ToastPushOutcome {
        if !notification_category_enabled(settings, request.kind) {
            return ToastPushOutcome {
                toast_id: None,
                shown: false,
                suppressed_toast: true,
                bell_played: false,
            };
        }

        if !settings.toast_enabled {
            let bell_played = if settings.bell_enabled && request.kind.triggers_bell() {
                bell.play_bell(request.kind);
                true
            } else {
                false
            };
            return ToastPushOutcome {
                toast_id: None,
                shown: false,
                suppressed_toast: true,
                bell_played,
            };
        }

        let title = sanitize_toast_title(&request.title, request.kind);
        let body = request
            .body
            .as_deref()
            .map(|raw| truncate_single_line(raw, MAX_TOAST_BODY_CHARS))
            .filter(|text| !text.is_empty());
        let expires_at_ms = compute_toast_expiry_ms(settings, now_ms);

        if let Some(key) = request.dedupe_key.as_deref()
            && let Some(existing_index) = self
                .toasts
                .iter()
                .position(|toast| toast.dedupe_key.as_deref() == Some(key))
        {
            let mut existing = self.toasts.remove(existing_index);
            existing.kind = request.kind;
            existing.title = title;
            existing.body = body;
            existing.session_id = request.session_id;
            existing.action = request.action;
            existing.created_at_ms = now_ms;
            existing.expires_at_ms = expires_at_ms;
            let existing_id = existing.id;
            self.toasts.push(existing);
            return ToastPushOutcome {
                toast_id: Some(existing_id),
                shown: true,
                suppressed_toast: false,
                bell_played: false,
            };
        }

        let bell_played = if settings.bell_enabled && request.kind.triggers_bell() {
            bell.play_bell(request.kind);
            true
        } else {
            false
        };

        let id = ToastId::new(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        self.toasts.push(Toast {
            id,
            kind: request.kind,
            title,
            body,
            session_id: request.session_id,
            action: request.action,
            dedupe_key: request.dedupe_key,
            created_at_ms: now_ms,
            expires_at_ms,
        });

        while self.toasts.len() > MAX_VISIBLE_TOASTS {
            self.toasts.remove(0);
        }

        ToastPushOutcome {
            toast_id: Some(id),
            shown: true,
            suppressed_toast: false,
            bell_played,
        }
    }

    /// Returns the earliest auto-dismiss deadline across active toasts, or `None` when idle or in click-to-dismiss mode.
    pub fn next_deadline_ms(&self) -> Option<u64> {
        self.toasts
            .iter()
            .filter_map(|toast| toast.expires_at_ms)
            .min()
    }

    /// Removes all toasts whose auto-dismiss deadline is due at `now_ms`, returning `true` when any were removed.
    pub fn prune_expired(&mut self, now_ms: u64) -> bool {
        let before = self.toasts.len();
        self.toasts
            .retain(|toast| toast.expires_at_ms.is_none_or(|deadline| now_ms < deadline));
        self.toasts.len() != before
    }

    /// Reconciles active toast timers and visibility immediately when `NotificationSettings` changes.
    pub fn on_settings_updated(&mut self, settings: &NotificationSettings, now_ms: u64) -> bool {
        if !settings.toast_enabled {
            if self.toasts.is_empty() {
                return false;
            }
            self.toasts.clear();
            return true;
        }

        let mut changed = false;
        let duration_ms = auto_dismiss_duration_ms(settings);
        for toast in &mut self.toasts {
            let next_expiry = if settings.auto_dismiss {
                Some(match toast.expires_at_ms {
                    Some(_) => toast.created_at_ms.saturating_add(duration_ms),
                    None => now_ms.saturating_add(duration_ms),
                })
            } else {
                None
            };
            if toast.expires_at_ms != next_expiry {
                toast.expires_at_ms = next_expiry;
                changed = true;
            }
        }
        if self.prune_expired(now_ms) {
            changed = true;
        }
        changed
    }

    /// Handles a user click on toast `id`'s body: removes the toast and returns any focus navigation outcome.
    pub fn click_toast(&mut self, id: ToastId) -> Option<ToastClickOutcome> {
        let index = self.toasts.iter().position(|toast| toast.id == id)?;
        let toast = self.toasts.remove(index);
        if let Some(session_id) = toast.session_id {
            Some(ToastClickOutcome::FocusSession(session_id))
        } else {
            Some(ToastClickOutcome::DismissedOnly)
        }
    }

    /// Handles a user click on toast `id`'s action button: removes the toast and returns the button's outcome.
    pub fn trigger_toast_action(&mut self, id: ToastId) -> Option<ToastClickOutcome> {
        let index = self.toasts.iter().position(|toast| toast.id == id)?;
        let action = self.toasts[index].action.as_ref()?.action.clone();
        self.toasts.remove(index);
        Some(match action {
            ToastAction::FocusSession(session_id) => ToastClickOutcome::FocusSession(session_id),
            ToastAction::OpenSettings => ToastClickOutcome::OpenSettings,
            ToastAction::ApproveLidSleepOverride => ToastClickOutcome::ApproveLidSleepOverride,
            ToastAction::EnableStatusLine => ToastClickOutcome::EnableStatusLine,
            ToastAction::SendRenameSlashCommand { session_id, title } => {
                ToastClickOutcome::SendRenameSlashCommand { session_id, title }
            }
        })
    }

    /// Dismisses toast `id` without triggering focus or action routing (`×` button).
    pub fn dismiss(&mut self, id: ToastId) -> bool {
        let Some(index) = self.toasts.iter().position(|toast| toast.id == id) else {
            return false;
        };
        self.toasts.remove(index);
        true
    }

    /// Dismisses all active toasts, returning the number removed.
    pub fn dismiss_all(&mut self) -> usize {
        let removed = self.toasts.len();
        self.toasts.clear();
        removed
    }

    /// Dismisses any `NeedsAttention` toast associated with `session_id` (for example when focused or closed).
    pub fn dismiss_for_session(&mut self, session_id: SessionId) -> bool {
        let before = self.toasts.len();
        self.toasts.retain(|toast| {
            !(toast.kind == ToastKind::NeedsAttention && toast.session_id == Some(session_id))
        });
        self.toasts.len() != before
    }

    /// Observes current live Sessions and fires deduplicated `NeedsAttention` toasts + Bell on newly-entered unfocused attention states.
    ///
    /// Returns `true` when the visible toast stack changed.
    pub fn sync_session_attention_transitions<B: BellPlayer>(
        &mut self,
        sessions: &[Session],
        settings: &NotificationSettings,
        now_ms: u64,
        bell: &mut B,
    ) -> bool {
        let mut current_unread: BTreeSet<SessionId> = BTreeSet::new();
        let mut changed = false;

        for session in sessions {
            if session.status == SessionStatus::NeedsAttention && session.unread_attention {
                current_unread.insert(session.id);
                if !self.tracked_unread_attention.contains(&session.id) {
                    let subtitle = session
                        .working_directory
                        .as_deref()
                        .filter(|dir| !dir.trim().is_empty())
                        .map(|dir| format!("{} · {}", session.host_id, dir))
                        .unwrap_or_else(|| format!("Host: {}", session.host_id));
                    let outcome = self.push(
                        ToastRequest::needs_attention(session.id, &session.title, Some(subtitle)),
                        settings,
                        now_ms,
                        bell,
                    );
                    if outcome.shown {
                        changed = true;
                    }
                }
            }
        }

        let cleared: Vec<SessionId> = self
            .tracked_unread_attention
            .difference(&current_unread)
            .copied()
            .collect();
        for session_id in cleared {
            if self.dismiss_for_session(session_id) {
                changed = true;
            }
        }

        self.tracked_unread_attention = current_unread;
        changed
    }
}

/// Serializes a live `Toast` into a stable JSON object for MCP and CLI control responses (`RULE-027`).
pub fn serialize_toast_payload(toast: &Toast) -> JsonValue {
    let mut out = BTreeMap::new();
    out.insert(
        "id".into(),
        JsonValue::Integer(toast.id.as_u64().min(i64::MAX as u64) as i64),
    );
    out.insert(
        "kind".into(),
        JsonValue::String(toast.kind.as_str().to_string()),
    );
    out.insert("title".into(), JsonValue::String(toast.title.clone()));
    out.insert(
        "body".into(),
        match &toast.body {
            Some(text) => JsonValue::String(text.clone()),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "session_id".into(),
        match toast.session_id {
            Some(id) => session_id_to_json(id),
            None => JsonValue::Null,
        },
    );
    out.insert(
        "action".into(),
        match &toast.action {
            Some(button) => {
                let mut action_obj = BTreeMap::new();
                action_obj.insert("label".into(), JsonValue::String(button.label.clone()));
                action_obj.insert(
                    "type".into(),
                    JsonValue::String(button.action.as_str().to_string()),
                );
                JsonValue::Object(action_obj)
            }
            None => JsonValue::Null,
        },
    );
    out.insert(
        "created_at_ms".into(),
        JsonValue::Integer(toast.created_at_ms.min(i64::MAX as u64) as i64),
    );
    out.insert(
        "expires_at_ms".into(),
        match toast.expires_at_ms {
            Some(ms) => JsonValue::Integer(ms.min(i64::MAX as u64) as i64),
            None => JsonValue::Null,
        },
    );
    JsonValue::Object(out)
}

/// Computes the canonical deduplication key for a Session's `NeedsAttention` toast.
fn attention_dedupe_key(session_id: SessionId) -> String {
    format!("attention:{}", session_id.raw())
}

/// Computes the auto-dismiss duration in milliseconds from clamped `NotificationSettings::auto_dismiss_secs`.
const fn auto_dismiss_duration_ms(settings: &NotificationSettings) -> u64 {
    clamp_toast_auto_dismiss_secs(settings.auto_dismiss_secs).saturating_mul(TOAST_MS_PER_SECOND)
}

/// Computes the optional monotonic expiration deadline for a toast created at `now_ms`.
const fn compute_toast_expiry_ms(settings: &NotificationSettings, now_ms: u64) -> Option<u64> {
    if settings.auto_dismiss {
        Some(now_ms.saturating_add(auto_dismiss_duration_ms(settings)))
    } else {
        None
    }
}

/// Sanitizes a toast headline to bounded single-line text, falling back to `kind.label()` if blank.
fn sanitize_toast_title(raw: &str, kind: ToastKind) -> String {
    let cleaned = truncate_single_line(raw, MAX_TOAST_TITLE_CHARS);
    if cleaned.is_empty() {
        kind.label().to_string()
    } else {
        cleaned
    }
}

/// Normalizes whitespace to a single line and truncates safely at Unicode scalar boundaries.
fn truncate_single_line(raw: &str, max_chars: usize) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}
