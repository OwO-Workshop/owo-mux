use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use crate::buddies::{BuddyStateController, parse_species_name};
use crate::controller::CockpitController;
use crate::domain::{BuddySpecies, HostId, SessionId, TicketId};
use crate::icon_packs::BuddyIconId;
use crate::json::{JsonValue, parse_json};
use crate::palette::{score_text_fields, tokenize_query_lower};
use crate::session_persistence::{
    PersistedSession, legacy_app_support_fallback_path, read_regular_text_file_if_exists,
    write_text_file_atomic,
};

/// Relative path under `$HOME` for the persisted closed-session history file on macOS (`PROG-051`).
pub const DEFAULT_SESSION_HISTORY_RELATIVE_PATH: &str =
    "Library/Application Support/owo/mux/session-history.json";
/// Legacy 1-release fallback relative path under `$HOME` for `session-history.json`.
pub const LEGACY_SESSION_HISTORY_RELATIVE_PATH: &str =
    "Library/Application Support/owo-mux/session-history.json";
/// Current schema version written to and accepted from `session-history.json` (`PROG-051`).
pub const SESSION_HISTORY_SCHEMA_VERSION: u32 = 1;
/// Maximum number of deduplicated closed Session entries retained in `session-history.json` (100 caps file size under ~32 KiB while keeping weeks of recent Sessions searchable) (`PROG-051`).
pub const MAX_SESSION_HISTORY_ENTRIES: usize = 100;

/// Milliseconds in one minute (`60 * 1_000`) for relative closed-timestamp formatting (`PROG-051`).
const MS_PER_MINUTE: u64 = 60_000;
/// Milliseconds in one hour (`60 * MS_PER_MINUTE`) for relative closed-timestamp formatting (`PROG-051`).
const MS_PER_HOUR: u64 = 3_600_000;
/// Milliseconds in one day (`24 * MS_PER_HOUR`) for relative closed-timestamp formatting (`PROG-051`).
const MS_PER_DAY: u64 = 86_400_000;

/// Maximum Unicode scalar count permitted for a persisted New Session Command (`PROG-051`).
pub const MAX_NEW_SESSION_COMMAND_CHARS: usize = 256;

/// Sanitizes an optional default shell/agent startup command by stripping control characters, trimming whitespace, and capping length.
pub fn sanitize_new_session_command(raw: Option<&str>) -> Option<String> {
    let text = raw?;
    let cleaned: String = text
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_NEW_SESSION_COMMAND_CHARS)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Metadata captured when a local or remote Session is closed cleanly and persisted to `session-history.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionHistoryEntry {
    /// Stable OwO Mux session identifier recorded when the Session closed (for example `"s-4"`), if known.
    pub session_id: Option<String>,
    /// User-visible Session title recorded when the Session closed.
    pub title: String,
    /// Owning Host identifier (`local`, `devbox`, etc.) for this Session.
    pub host_id: HostId,
    /// Last known working directory of the Session when closed, if any.
    pub working_directory: Option<String>,
    /// Optional `tmux` pane identifier (for example `%3`) if this Session was backed by `tmux`.
    pub tmux_pane_id: Option<String>,
    /// Built-in Buddy species displayed for this Session when closed, if any.
    pub buddy_species: Option<BuddySpecies>,
    /// Optional cross-pack Buddy icon override (`"<pack>:<slug>"`) saved when closed.
    pub buddy_icon: Option<BuddyIconId>,
    /// Canonical Ticket identifier linked to this Session when closed, if any.
    pub linked_ticket_id: Option<TicketId>,
    /// Coding agent's own session or conversation ID recorded when the Session closed, if known.
    pub agent_session_id: Option<String>,
    /// Wall-clock UNIX epoch timestamp in milliseconds when this Session was closed.
    pub closed_at_ms: u64,
}

impl SessionHistoryEntry {
    /// Returns `true` when `self` and `other` refer to the same Session by `(host_id, tmux_pane_id)`
    /// (when both carry a pane ID) or by `(host_id, working_directory, title)`.
    pub fn matches_dedup_key(&self, other: &Self) -> bool {
        if self.host_id != other.host_id {
            return false;
        }
        let same_pane = self.tmux_pane_id.is_some() && self.tmux_pane_id == other.tmux_pane_id;
        let same_identity =
            self.working_directory == other.working_directory && self.title == other.title;
        same_pane || same_identity
    }

    /// Returns the preferred monospace session identifier for UI display (`agent_session_id`, `session_id`, `tmux_pane_id`, or a deterministic `s-` fallback).
    pub fn display_session_id(&self) -> String {
        if let Some(id) = self
            .agent_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return id.to_string();
        }
        if let Some(id) = self
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return id.to_string();
        }
        if let Some(id) = self
            .tmux_pane_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return id.to_string();
        }
        format!("s-{:05}", self.closed_at_ms % 100_000)
    }

    /// Projects this closed history entry into a `PersistedSession` for shared metadata restoration (`RULE-027`).
    pub fn to_persisted_session(&self) -> PersistedSession {
        PersistedSession {
            host_id: self.host_id.clone(),
            title: self.title.clone(),
            user_named: false,
            working_directory: self.working_directory.clone(),
            linked_ticket_id: self.linked_ticket_id.clone(),
            buddy_species: self.buddy_species,
            buddy_icon: self.buddy_icon,
            custom_buddy_id: None,
            buddy_note: None,
            active: false,
            tmux_pane_id: self.tmux_pane_id.clone(),
            folder_id: None,
            agent_profile: None,
            webview: None,
            built_in_webview: None,
            is_helper: false,
        }
    }
}

/// Ordered, deduplicated collection of recently closed Sessions capped at `MAX_SESSION_HISTORY_ENTRIES`,
/// alongside Manage Panel default New Session Command configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionHistory {
    /// Closed Session entries maintained in most-recent-first (`closed_at_ms` descending) order.
    entries: Vec<SessionHistoryEntry>,
    /// Optional default shell or coding agent startup command configured in the Manage Panel.
    new_session_command: Option<String>,
}

impl SessionHistory {
    /// Creates an empty `SessionHistory`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a normalized `SessionHistory` sorted most-recent-first, deduplicated, and capped at `MAX_SESSION_HISTORY_ENTRIES`.
    pub fn from_entries(entries: Vec<SessionHistoryEntry>) -> Self {
        let mut indexed: Vec<(usize, SessionHistoryEntry)> =
            entries.into_iter().enumerate().collect();
        indexed.sort_by(|(idx_a, a), (idx_b, b)| {
            b.closed_at_ms
                .cmp(&a.closed_at_ms)
                .then_with(|| idx_a.cmp(idx_b))
        });

        let mut normalized: Vec<SessionHistoryEntry> =
            Vec::with_capacity(indexed.len().min(MAX_SESSION_HISTORY_ENTRIES));
        for (_, entry) in indexed {
            if normalized
                .iter()
                .any(|existing| existing.matches_dedup_key(&entry))
            {
                continue;
            }
            normalized.push(entry);
            if normalized.len() >= MAX_SESSION_HISTORY_ENTRIES {
                break;
            }
        }
        Self {
            entries: normalized,
            new_session_command: None,
        }
    }

    /// Returns the configured default shell/agent startup command for new Sessions, if set.
    pub fn new_session_command(&self) -> Option<&str> {
        self.new_session_command.as_deref()
    }

    /// Updates the configured default shell/agent startup command, returning `true` when the normalized value changed.
    pub fn set_new_session_command(&mut self, command: Option<&str>) -> bool {
        let normalized = sanitize_new_session_command(command);
        if self.new_session_command == normalized {
            return false;
        }
        self.new_session_command = normalized;
        true
    }

    /// Returns all persisted closed Session entries in most-recent-first order.
    pub fn entries(&self) -> &[SessionHistoryEntry] {
        &self.entries
    }

    /// Returns `true` when no closed Session entries are stored.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the number of stored closed Session entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Records a newly closed Session, deduplicating matching entries (most-recent-wins), preserving
    /// most-recent-first order, and capping the retained list at `MAX_SESSION_HISTORY_ENTRIES`.
    pub fn record(&mut self, entry: SessionHistoryEntry) {
        if self.entries.iter().any(|existing| {
            existing.matches_dedup_key(&entry) && existing.closed_at_ms > entry.closed_at_ms
        }) {
            return;
        }
        self.entries
            .retain(|existing| !existing.matches_dedup_key(&entry));
        let insert_at = self
            .entries
            .iter()
            .position(|existing| existing.closed_at_ms <= entry.closed_at_ms)
            .unwrap_or(self.entries.len());
        self.entries.insert(insert_at, entry);
        self.entries.truncate(MAX_SESSION_HISTORY_ENTRIES);
    }

    /// Returns the most recent closed history entry matching `(host_id, tmux_pane_id)`, if any.
    pub fn find_by_tmux_pane(
        &self,
        host_id: &HostId,
        tmux_pane_id: &str,
    ) -> Option<&SessionHistoryEntry> {
        self.entries.iter().find(|entry| {
            &entry.host_id == host_id && entry.tmux_pane_id.as_deref() == Some(tmux_pane_id)
        })
    }

    /// Removes the first entry exactly equal to `target`, returning `true` when an entry was removed.
    pub fn remove_entry(&mut self, target: &SessionHistoryEntry) -> bool {
        let Some(index) = self.entries.iter().position(|entry| entry == target) else {
            return false;
        };
        self.entries.remove(index);
        true
    }

    /// Clears all stored closed Session entries, returning `true` when at least one entry was removed.
    pub fn clear(&mut self) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        self.entries.clear();
        true
    }
}

/// Typed errors returned when loading, parsing, or atomically saving `session-history.json` (`PROG-069`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionHistoryError {
    /// Input JSON was malformed or violated the `session-history.json` schema.
    Parse(String),
    /// Schema `version` number is not supported by this build.
    UnsupportedVersion(u64),
    /// Filesystem I/O failed while reading or atomically writing `session-history.json`.
    Io {
        /// Short description of the filesystem step that failed.
        context: String,
        /// Underlying OS error string.
        message: String,
    },
}

impl SessionHistoryError {
    /// Wraps a `std::io::Error` with its failing filesystem step description.
    fn io(context: impl Into<String>, err: &std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            message: err.to_string(),
        }
    }
}

impl fmt::Display for SessionHistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(message) => write!(f, "invalid session-history.json: {message}"),
            Self::UnsupportedVersion(version) => {
                write!(
                    f,
                    "unsupported session-history.json schema version {version}"
                )
            }
            Self::Io { context, message } => {
                write!(f, "session-history.json I/O failed ({context}): {message}")
            }
        }
    }
}

impl std::error::Error for SessionHistoryError {}

/// Computes the canonical macOS Application Support path for `session-history.json` under `home_dir`.
pub fn default_session_history_path(home_dir: &Path) -> PathBuf {
    home_dir.join(DEFAULT_SESSION_HISTORY_RELATIVE_PATH)
}

/// Serializes `history` into compact RFC 8259 JSON with a trailing newline using `owo_mux_core::json`.
pub fn serialize_session_history(history: &SessionHistory) -> String {
    let entries_json = history
        .entries()
        .iter()
        .map(history_entry_to_json)
        .collect();

    let mut root = BTreeMap::new();
    root.insert(
        "version".into(),
        JsonValue::Integer(i64::from(SESSION_HISTORY_SCHEMA_VERSION)),
    );
    root.insert("entries".into(), JsonValue::Array(entries_json));
    if let Some(command) = history.new_session_command() {
        root.insert(
            "new_session_command".into(),
            JsonValue::String(command.to_string()),
        );
    }

    let mut serialized = JsonValue::Object(root).to_json_string();
    serialized.push('\n');
    serialized
}

/// Parses, validates, deduplicates, and caps a `session-history.json` document into a `SessionHistory`.
pub fn parse_session_history(input: &str) -> Result<SessionHistory, SessionHistoryError> {
    let parsed = parse_json(input).map_err(|err| SessionHistoryError::Parse(err.to_string()))?;
    let Some(root) = parsed.as_object() else {
        return Err(SessionHistoryError::Parse(
            "root value must be a JSON object".into(),
        ));
    };

    let version = root
        .get("version")
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| {
            SessionHistoryError::Parse("missing or invalid integer `version` field".into())
        })?;
    if version != u64::from(SESSION_HISTORY_SCHEMA_VERSION) {
        return Err(SessionHistoryError::UnsupportedVersion(version));
    }

    let raw_entries = root
        .get("entries")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| {
            SessionHistoryError::Parse("missing or invalid array `entries` field".into())
        })?;

    let mut entries = Vec::with_capacity(raw_entries.len());
    for (index, item) in raw_entries.iter().enumerate() {
        entries.push(parse_history_entry(item, index)?);
    }

    let new_session_command = match root.get("new_session_command") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::String(raw)) => sanitize_new_session_command(Some(raw)),
        Some(_) => {
            return Err(SessionHistoryError::Parse(
                "new_session_command must be a string or null".into(),
            ));
        }
    };

    let mut history = SessionHistory::from_entries(entries);
    history.new_session_command = new_session_command;
    Ok(history)
}

/// Loads and parses `session-history.json` from `path`, falling back for 1 release to
/// `~/Library/Application Support/owo-mux/session-history.json` when `path` is canonical and absent (`PROG-074`).
pub fn load_session_history(path: &Path) -> Result<Option<SessionHistory>, SessionHistoryError> {
    match load_session_history_exact(path)? {
        Some(history) => Ok(Some(history)),
        None => match legacy_app_support_fallback_path(path) {
            Some(legacy_path) => load_session_history_exact(&legacy_path),
            None => Ok(None),
        },
    }
}

/// Loads and parses `session-history.json` from an exact `path`, rejecting symlinks and non-regular files.
fn load_session_history_exact(path: &Path) -> Result<Option<SessionHistory>, SessionHistoryError> {
    let Some(raw) = read_regular_text_file_if_exists(path, "session-history.json")
        .map_err(|(context, err)| SessionHistoryError::io(context, &err))?
    else {
        return Ok(None);
    };
    parse_session_history(&raw).map(Some)
}

/// Writes `history` atomically to `path` via a same-directory temporary file (`0o600`), `sync_all`, and `rename`.
pub fn save_session_history_atomic(
    path: &Path,
    history: &SessionHistory,
) -> Result<(), SessionHistoryError> {
    let payload = serialize_session_history(history);
    write_text_file_atomic(path, &payload)
        .map_err(|(context, err)| SessionHistoryError::io(context, &err))
}

/// Captures a `SessionHistoryEntry` snapshot for `session_id` immediately before closing it cleanly.
pub fn capture_closed_session_history_entry<F>(
    controller: &CockpitController,
    buddies: &BuddyStateController,
    session_id: SessionId,
    closed_at_ms: u64,
    tmux_pane_lookup: F,
) -> Option<SessionHistoryEntry>
where
    F: Fn(SessionId) -> Option<String>,
{
    let session = controller.session(session_id)?;
    let title = session.title.trim();
    // Reopening from history spawns a regular PTY, so skip webviews and docked OwO Helper sessions.
    if title.is_empty() || session.is_webview() || session.is_helper {
        return None;
    }
    let buddy_icon = buddies.icon_override(session_id);
    let buddy_species = buddies.species_override(session_id);

    Some(SessionHistoryEntry {
        session_id: Some(format!("s-{}", session_id.raw())),
        title: title.to_string(),
        host_id: session.host_id.clone(),
        working_directory: session.working_directory.clone(),
        tmux_pane_id: tmux_pane_lookup(session_id),
        buddy_species,
        buddy_icon,
        linked_ticket_id: session.linked_ticket_id.clone(),
        agent_session_id: session.agent_session_id.clone(),
        closed_at_ms,
    })
}

/// Formats a compact human-readable relative age (`just now`, `Nm ago`, `Nh ago`, `Nd ago`) for a closed Session.
///
/// Deliberately clamps backward clock skew (`now_ms < closed_at_ms`) to `0` via `saturating_sub` (`PROG-072`).
pub fn format_relative_closed_age(closed_at_ms: u64, now_ms: u64) -> String {
    let elapsed_ms = now_ms.saturating_sub(closed_at_ms);
    if elapsed_ms < MS_PER_MINUTE {
        "just now".to_string()
    } else if elapsed_ms < MS_PER_HOUR {
        let minutes = elapsed_ms / MS_PER_MINUTE;
        format!("{minutes}m ago")
    } else if elapsed_ms < MS_PER_DAY {
        let hours = elapsed_ms / MS_PER_HOUR;
        format!("{hours}h ago")
    } else {
        let days = elapsed_ms / MS_PER_DAY;
        format!("{days}d ago")
    }
}

/// Pure view input representing one live remote or local `tmux` pane not currently attached to the Sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnattachedPaneItem {
    /// Owning Host identifier (for example `devbox` or `local`).
    pub host_id: HostId,
    /// Live `tmux` pane identifier (for example `%3`).
    pub tmux_pane_id: String,
    /// Live `tmux` window identifier (for example `@2`), used when attaching via `adopt_pane`.
    pub tmux_window_id: String,
    /// Human-readable title displayed in the Session Tracker and Command Palette.
    pub title: String,
    /// Latest known working directory reported by `tmux`, if any.
    pub working_directory: Option<String>,
    /// Foreground command currently executing in the pane, if known.
    pub current_command: Option<String>,
}

/// Visual section grouping items inside the Session Tracker modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTrackerSection {
    /// Live `tmux` panes discovered on configured Hosts that are not currently shown in the Sidebar.
    UnattachedLivePanes,
    /// Recently closed Sessions persisted in `session-history.json`.
    PreviousSessions,
}

impl SessionTrackerSection {
    /// Uppercase section heading rendered above each group inside the Session Tracker modal.
    pub const fn heading(self) -> &'static str {
        match self {
            Self::UnattachedLivePanes => "UNATTACHED LIVE PANES",
            Self::PreviousSessions => "PREVIOUS SESSIONS",
        }
    }
}

/// Single actionable row item inside the Session Tracker modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionTrackerItem {
    /// Live unattached `tmux` pane that re-attaches without spawning a duplicate.
    UnattachedPane(UnattachedPaneItem),
    /// Closed Session entry that spawns a fresh Session (or re-attaches if its pane is still live).
    PreviousSession(SessionHistoryEntry),
}

impl SessionTrackerItem {
    /// Returns the visual section owning this item.
    pub const fn section(&self) -> SessionTrackerSection {
        match self {
            Self::UnattachedPane(_) => SessionTrackerSection::UnattachedLivePanes,
            Self::PreviousSession(_) => SessionTrackerSection::PreviousSessions,
        }
    }

    /// Returns the primary display title for this item.
    pub fn title(&self) -> &str {
        match self {
            Self::UnattachedPane(pane) => &pane.title,
            Self::PreviousSession(entry) => &entry.title,
        }
    }

    /// Returns the last known working directory for this item, if any.
    pub fn working_directory(&self) -> Option<&str> {
        match self {
            Self::UnattachedPane(pane) => pane.working_directory.as_deref(),
            Self::PreviousSession(entry) => entry.working_directory.as_deref(),
        }
    }
}

/// Concrete cockpit action resolved when activating a Session Tracker or history row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionTrackerAction {
    /// Focuses an already-open live Session in the Sidebar without spawning or re-attaching a duplicate.
    FocusLiveSession(SessionId),
    /// Re-attaches an unattached live `tmux` pane into the Sidebar without spawning a new shell.
    AttachUnattachedPane {
        /// Live unattached `tmux` pane to adopt.
        pane: UnattachedPaneItem,
        /// Optional closed history metadata to restore alongside adoption.
        restored_metadata: Option<SessionHistoryEntry>,
    },
    /// Spawns a fresh Session from a closed history entry when no live pane exists.
    ReopenClosedSession(SessionHistoryEntry),
}

/// Returns the already-open live `SessionId` matching `item` by `(host_id, tmux_pane_id)`, if any (`RULE-027`).
pub fn tracker_item_live_session_id(
    item: &SessionTrackerItem,
    live_sessions_by_pane: &HashMap<(HostId, String), SessionId>,
) -> Option<SessionId> {
    match item {
        SessionTrackerItem::UnattachedPane(pane) => live_sessions_by_pane
            .get(&(pane.host_id.clone(), pane.tmux_pane_id.clone()))
            .copied(),
        SessionTrackerItem::PreviousSession(entry) => {
            entry.tmux_pane_id.as_ref().and_then(|pane_id| {
                live_sessions_by_pane
                    .get(&(entry.host_id.clone(), pane_id.clone()))
                    .copied()
            })
        }
    }
}

/// Resolves whether activating `item` focuses an already-open live Session, re-attaches a live unattached pane,
/// or reopens a closed Session (`RULE-027`).
pub fn resolve_session_tracker_action(
    item: &SessionTrackerItem,
    live_sessions_by_pane: &HashMap<(HostId, String), SessionId>,
    unattached_panes: &[UnattachedPaneItem],
) -> SessionTrackerAction {
    if let Some(existing_id) = tracker_item_live_session_id(item, live_sessions_by_pane) {
        return SessionTrackerAction::FocusLiveSession(existing_id);
    }
    match item {
        SessionTrackerItem::UnattachedPane(pane) => SessionTrackerAction::AttachUnattachedPane {
            pane: pane.clone(),
            restored_metadata: None,
        },
        SessionTrackerItem::PreviousSession(entry) => {
            if let Some(pane_id) = entry.tmux_pane_id.as_deref()
                && let Some(live_pane) = unattached_panes
                    .iter()
                    .find(|pane| pane.host_id == entry.host_id && pane.tmux_pane_id == pane_id)
            {
                return SessionTrackerAction::AttachUnattachedPane {
                    pane: live_pane.clone(),
                    restored_metadata: Some(entry.clone()),
                };
            }
            SessionTrackerAction::ReopenClosedSession(entry.clone())
        }
    }
}

/// Ranked Session Tracker candidate paired with formatted subtitle and character highlight indices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankedSessionTrackerItem {
    /// Actionable unattached pane or closed history entry.
    pub item: SessionTrackerItem,
    /// Formatted context subtitle (`<host> · <cwd>` or `<host> · <cmd> · <cwd>`) highlighted on match.
    pub subtitle: String,
    /// Combined multi-token fuzzy score (`0` for an empty query).
    pub score: i64,
    /// Strictly ascending Unicode scalar indices matched in `item.title()`.
    pub title_matched_indices: Vec<usize>,
    /// Strictly ascending Unicode scalar indices matched in `subtitle`.
    pub subtitle_matched_indices: Vec<usize>,
}

/// Formats the host/command/CWD context line for an unattached live `tmux` pane (`RULE-027`).
pub fn format_unattached_pane_subtitle(pane: &UnattachedPaneItem) -> String {
    let mut parts: Vec<&str> = vec![pane.host_id.as_str()];
    if let Some(cmd) = pane
        .current_command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(cmd);
    }
    if let Some(cwd) = pane
        .working_directory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(cwd);
    }
    parts.join(" · ")
}

/// Formats the host/CWD context line for a closed `SessionHistoryEntry` (`RULE-027`).
pub fn format_history_entry_subtitle(entry: &SessionHistoryEntry) -> String {
    match entry
        .working_directory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(cwd) => format!("{} · {cwd}", entry.host_id),
        None => entry.host_id.to_string(),
    }
}

/// Filters and ranks `unattached_panes` and `history_entries` against `query` across title, host, and working directory.
///
/// Builds space-separated fallback search keywords for a closed `SessionHistoryEntry` (`RULE-027`).
pub(crate) fn history_entry_keywords(entry: &SessionHistoryEntry) -> String {
    let mut keywords = entry.host_id.to_string();
    if let Some(session_id) = entry.session_id.as_deref() {
        keywords.push(' ');
        keywords.push_str(session_id);
    }
    if let Some(pane_id) = entry.tmux_pane_id.as_deref() {
        keywords.push(' ');
        keywords.push_str(pane_id);
    }
    if let Some(ticket_id) = entry.linked_ticket_id.as_ref() {
        keywords.push(' ');
        keywords.push_str(ticket_id.as_str());
    }
    if let Some(agent_session_id) = entry.agent_session_id.as_deref() {
        keywords.push(' ');
        keywords.push_str(agent_session_id);
    }
    if let Some(icon) = entry.buddy_icon {
        keywords.push(' ');
        keywords.push_str(icon.label());
    } else if let Some(species) = entry.buddy_species {
        keywords.push(' ');
        keywords.push_str(species.label());
    }
    keywords
}

/// Filters and ranks `unattached_panes` and `history_entries` against `query` across title, host, and working directory.
///
/// Deduplicates any closed history entry whose `(host_id, tmux_pane_id)` is already listed as a live unattached pane,
/// keeps `UnattachedLivePanes` grouped ahead of `PreviousSessions`, and sorts matches within each section using the
/// shared fuzzy scorer from `palette.rs` (`RULE-027`).
pub fn rank_session_tracker_items(
    query: &str,
    unattached_panes: &[UnattachedPaneItem],
    history_entries: &[SessionHistoryEntry],
) -> Vec<RankedSessionTrackerItem> {
    let tokens = tokenize_query_lower(query);
    let unattached_keys: HashSet<(&HostId, &str)> = unattached_panes
        .iter()
        .map(|pane| (&pane.host_id, pane.tmux_pane_id.as_str()))
        .collect();

    let mut ranked_unattached: Vec<(usize, RankedSessionTrackerItem)> = unattached_panes
        .iter()
        .enumerate()
        .filter_map(|(index, pane)| {
            let subtitle = format_unattached_pane_subtitle(pane);
            let keywords = format!(
                "{} {} {}",
                pane.host_id, pane.tmux_pane_id, pane.tmux_window_id
            );
            let (score, title_indices, subtitle_indices) =
                score_text_fields(&tokens, &pane.title, &subtitle, &keywords)?;
            Some((
                index,
                RankedSessionTrackerItem {
                    item: SessionTrackerItem::UnattachedPane(pane.clone()),
                    subtitle,
                    score,
                    title_matched_indices: title_indices,
                    subtitle_matched_indices: subtitle_indices,
                },
            ))
        })
        .collect();

    let mut ranked_history: Vec<(usize, RankedSessionTrackerItem)> = history_entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            !entry
                .tmux_pane_id
                .as_deref()
                .is_some_and(|pane_id| unattached_keys.contains(&(&entry.host_id, pane_id)))
        })
        .filter_map(|(index, entry)| {
            let subtitle = format_history_entry_subtitle(entry);
            let keywords = history_entry_keywords(entry);
            let (score, title_indices, subtitle_indices) =
                score_text_fields(&tokens, &entry.title, &subtitle, &keywords)?;
            Some((
                index,
                RankedSessionTrackerItem {
                    item: SessionTrackerItem::PreviousSession(entry.clone()),
                    subtitle,
                    score,
                    title_matched_indices: title_indices,
                    subtitle_matched_indices: subtitle_indices,
                },
            ))
        })
        .collect();

    if !tokens.is_empty() {
        ranked_unattached
            .sort_by(|(idx_a, a), (idx_b, b)| b.score.cmp(&a.score).then_with(|| idx_a.cmp(idx_b)));
        ranked_history
            .sort_by(|(idx_a, a), (idx_b, b)| b.score.cmp(&a.score).then_with(|| idx_a.cmp(idx_b)));
    }

    let capacity = ranked_unattached.len().saturating_add(ranked_history.len());
    let mut combined = Vec::with_capacity(capacity);
    combined.extend(ranked_unattached.into_iter().map(|(_, item)| item));
    combined.extend(ranked_history.into_iter().map(|(_, item)| item));
    combined
}

/// Serializes one `SessionHistoryEntry` into a deterministic `JsonValue::Object`.
fn history_entry_to_json(entry: &SessionHistoryEntry) -> JsonValue {
    let mut map = BTreeMap::new();
    map.insert(
        "session_id".into(),
        optional_string_to_json(entry.session_id.as_deref()),
    );
    map.insert("title".into(), JsonValue::String(entry.title.clone()));
    map.insert(
        "host_id".into(),
        JsonValue::String(entry.host_id.to_string()),
    );
    map.insert(
        "working_directory".into(),
        optional_string_to_json(entry.working_directory.as_deref()),
    );
    map.insert(
        "tmux_pane_id".into(),
        optional_string_to_json(entry.tmux_pane_id.as_deref()),
    );
    map.insert(
        "buddy_species".into(),
        optional_string_to_json(entry.buddy_species.map(BuddySpecies::slug)),
    );
    let buddy_icon_wire = entry.buddy_icon.map(BuddyIconId::wire_id);
    map.insert(
        "buddy_icon".into(),
        optional_string_to_json(buddy_icon_wire.as_deref()),
    );
    map.insert(
        "linked_ticket_id".into(),
        optional_string_to_json(entry.linked_ticket_id.as_ref().map(TicketId::as_str)),
    );
    map.insert(
        "agent_session_id".into(),
        optional_string_to_json(entry.agent_session_id.as_deref()),
    );
    let closed_at_i64 = i64::try_from(entry.closed_at_ms).unwrap_or(i64::MAX);
    map.insert("closed_at_ms".into(), JsonValue::Integer(closed_at_i64));
    JsonValue::Object(map)
}

/// Converts an optional string slice into `JsonValue::String` or `JsonValue::Null`.
fn optional_string_to_json(value: Option<&str>) -> JsonValue {
    match value {
        Some(text) => JsonValue::String(text.to_string()),
        None => JsonValue::Null,
    }
}

/// Parses and validates one entry from `entries[index]` in `session-history.json`.
fn parse_history_entry(
    value: &JsonValue,
    index: usize,
) -> Result<SessionHistoryEntry, SessionHistoryError> {
    let Some(map) = value.as_object() else {
        return Err(SessionHistoryError::Parse(format!(
            "entries[{index}] must be a JSON object"
        )));
    };

    let session_id = parse_optional_string(map, "session_id", index)?;
    let title = require_non_empty_string(map, "title", index)?;
    let host_id = require_non_empty_string(map, "host_id", index)?;
    let working_directory = parse_optional_string(map, "working_directory", index)?;
    let tmux_pane_id = parse_optional_string(map, "tmux_pane_id", index)?;
    let raw_buddy_icon = parse_optional_string(map, "buddy_icon", index)?;
    let buddy_icon = raw_buddy_icon
        .as_deref()
        .and_then(|raw| BuddyIconId::parse_wire_id(raw).ok());
    let has_unrecognized_icon = raw_buddy_icon.is_some() && buddy_icon.is_none();
    let buddy_species = if has_unrecognized_icon {
        None
    } else {
        parse_optional_string(map, "buddy_species", index)?
            .and_then(|raw| parse_species_name(&raw).ok())
    };
    let linked_ticket_id =
        parse_optional_string(map, "linked_ticket_id", index)?.map(TicketId::new);
    let agent_session_id = parse_optional_string(map, "agent_session_id", index)?;
    let closed_at_ms = map
        .get("closed_at_ms")
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| {
            SessionHistoryError::Parse(format!(
                "entries[{index}].closed_at_ms must be a non-negative integer"
            ))
        })?;

    Ok(SessionHistoryEntry {
        session_id,
        title,
        host_id: HostId::new(host_id),
        working_directory,
        tmux_pane_id,
        buddy_species,
        buddy_icon,
        linked_ticket_id,
        agent_session_id,
        closed_at_ms,
    })
}

/// Extracts and trims a required non-empty string field `key` from `entries[index]`.
fn require_non_empty_string(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    index: usize,
) -> Result<String, SessionHistoryError> {
    let Some(raw) = map.get(key).and_then(JsonValue::as_str) else {
        return Err(SessionHistoryError::Parse(format!(
            "entries[{index}].{key} must be a non-empty string"
        )));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SessionHistoryError::Parse(format!(
            "entries[{index}].{key} cannot be empty"
        )));
    }
    Ok(trimmed.to_string())
}

/// Extracts an optional string field `key` from `entries[index]`, treating missing, `null`, or blank strings as `None`.
fn parse_optional_string(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    index: usize,
) -> Result<Option<String>, SessionHistoryError> {
    match map.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(_) => Err(SessionHistoryError::Parse(format!(
            "entries[{index}].{key} must be a string or null"
        ))),
    }
}
