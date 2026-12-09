use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::agents::is_valid_agent_id;
use crate::assets::validate_buddy_selection_id;
use crate::buddies::{BuddyStateController, parse_species_name};
use crate::controller::CockpitController;
use crate::domain::{
    BuddySpecies, HostId, Session, SessionFolder, SessionId, TicketId, sanitize_folder_name,
};
use crate::error::CoreError;
use crate::icon_packs::BuddyIconId;
use crate::json::{JsonValue, parse_json};
use crate::owo_ui::{MuxBuiltInSurface, OwOUiWebViewTarget};
use crate::runtime::CockpitRuntime;
use crate::session_backend::SessionBackend;
use crate::terminal::TerminalBackend;
use crate::tickets::decode_working_directory_path;

/// Relative path under `$HOME` for the persisted open-session state file on macOS.
pub const DEFAULT_SESSIONS_STATE_RELATIVE_PATH: &str =
    "Library/Application Support/owo/mux/sessions.json";
/// Legacy 1-release fallback relative path under `$HOME` for `sessions.json`.
pub const LEGACY_SESSIONS_STATE_RELATIVE_PATH: &str =
    "Library/Application Support/owo-mux/sessions.json";
/// Current schema version written to and accepted from `sessions.json`.
pub const SESSIONS_SCHEMA_VERSION: u32 = 1;
/// Maximum UTF-8 byte length accepted when reading or parsing `sessions.json` (`2 MiB` bounds memory before JSON parsing, `PROG-051`).
pub const MAX_SESSIONS_STATE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum number of persisted Sessions accepted from `sessions.json` (`PROG-051`).
pub const MAX_PERSISTED_SESSIONS: usize = 256;
/// Maximum number of persisted Sidebar folders accepted from `sessions.json` (`PROG-051`).
pub const MAX_PERSISTED_FOLDERS: usize = 256;
/// Maximum UTF-8 byte length allowed for a persisted Sidebar folder identifier (`PROG-051`).
pub const MAX_FOLDER_ID_BYTES: usize = 64;
/// macOS `<sys/fcntl.h>` `O_NOFOLLOW` flag refusing to follow symlinks atomically on `open(2)` (`PROG-051`).
#[cfg(target_os = "macos")]
const MACOS_O_NOFOLLOW: i32 = 0x0000_0100;
/// macOS `<sys/fcntl.h>` `O_NONBLOCK` flag preventing `open(2)` from blocking if a state path is swapped to a FIFO (`PROG-051`).
#[cfg(target_os = "macos")]
const MACOS_O_NONBLOCK: i32 = 0x0000_0004;
/// Owner-only directory permissions (`0o700`) applied when creating new private config/runtime directories on Unix.
#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
/// Owner-only file permissions (`0o600`) applied to persisted `sessions.json` on Unix.
#[cfg(unix)]
const SESSIONS_FILE_MODE: u32 = 0o600;

/// Monotonic counter keeping atomic temp-file names unique within a process.
static NEXT_TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Serialized metadata for one open local or remote Session persisted across app restarts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedSession {
    /// Owning Host identifier (`local`, `devbox`, etc.) for this Session.
    pub host_id: HostId,
    /// User-visible Session title preserved across restarts.
    pub title: String,
    /// Whether the user explicitly named this Session, keeping `title` immune to OSC and other auto-renames.
    pub user_named: bool,
    /// Last known working directory restored on local relaunch (falling back to `$HOME` if missing).
    pub working_directory: Option<String>,
    /// Canonical Ticket identifier linked to this Session, if any.
    pub linked_ticket_id: Option<TicketId>,
    /// Optional built-in Buddy species override saved for this Session (legacy Pack 1 field).
    pub buddy_species: Option<BuddySpecies>,
    /// Optional cross-pack Buddy icon override (`"<pack>:<slug>"`) saved for this Session.
    pub buddy_icon: Option<BuddyIconId>,
    /// Optional custom or local-pack Buddy character override (`"<slug>"` or `"pack:<pack-id>:<char-id>"`) saved for this Session.
    pub custom_buddy_id: Option<String>,
    /// Optional Buddy status note saved for this Session.
    pub buddy_note: Option<String>,
    /// Whether this Session was the active focused Session when `sessions.json` was written.
    pub active: bool,
    /// Remote `tmux` pane identifier (for example `%3`) used to re-associate remote panes on startup.
    pub tmux_pane_id: Option<String>,
    /// Optional Sidebar folder identifier grouping this Session (`None` means root level).
    pub folder_id: Option<String>,
    /// Optional validated `[agents.<id>]` profile identifier persisted across restarts.
    pub agent_profile: Option<String>,
    /// `owo ui` target for a webview Session, restored without a PTY (`None` for terminal Sessions).
    pub webview: Option<OwOUiWebViewTarget>,
    /// Built-in `owo-mux://` surface for a webview Session, restored without a PTY (`None` for other Sessions).
    pub built_in_webview: Option<MuxBuiltInSurface>,
    /// Whether this Session is the dedicated OwO Helper session.
    pub is_helper: bool,
}

/// Display mode of the Left Sessions Sidebar (`Expanded` 264 px or `Condensed` 60 px icon rail).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarMode {
    /// Full 264 px Sessions Sidebar displaying titles, subtitles, hosts, and full footer controls.
    #[default]
    Expanded,
    /// Compact 60 px icon-only Sessions rail displaying Buddy tiles and compact icon footer controls.
    Condensed,
}

impl SidebarMode {
    /// Returns the stable wire string persisted under `"sidebar_mode"` in `sessions.json`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Expanded => "expanded",
            Self::Condensed => "condensed",
        }
    }

    /// Parses a trimmed, case-insensitive wire string from `sessions.json` into a `SidebarMode`,
    /// migrating legacy `"hidden"` values gracefully to `Condensed` and returning `None` for unknown values.
    pub fn from_wire_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "expanded" => Some(Self::Expanded),
            "condensed" | "hidden" => Some(Self::Condensed),
            _ => None,
        }
    }

    /// Toggles between `Expanded` and `Condensed`.
    pub const fn toggle_condensed(self) -> Self {
        match self {
            Self::Expanded => Self::Condensed,
            Self::Condensed => Self::Expanded,
        }
    }
}

/// Ordered collection of persisted open Sessions, Sidebar folders, Sidebar display mode, and dismissed remote panes stored in `sessions.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PersistedSessionsState {
    /// Persisted Sessions in Sidebar display order.
    pub sessions: Vec<PersistedSession>,
    /// Persisted collapsible Sidebar Session folders in display order.
    pub folders: Vec<SessionFolder>,
    /// Persisted Left Sessions Sidebar display mode (`Expanded` or `Condensed`).
    pub sidebar_mode: SidebarMode,
    /// Per-Host sets of remote `tmux` pane identifiers explicitly closed/detached by the user.
    pub dismissed_remote_panes: BTreeMap<HostId, BTreeSet<String>>,
}

impl PersistedSessionsState {
    /// Returns `self` with `folders` set for fluent builder chaining alongside `capture_persisted_sessions`.
    pub fn with_folders(mut self, folders: Vec<SessionFolder>) -> Self {
        self.folders = folders;
        self
    }

    /// Returns `self` with `sidebar_mode` set for fluent builder chaining alongside `capture_persisted_sessions`.
    pub const fn with_sidebar_mode(mut self, sidebar_mode: SidebarMode) -> Self {
        self.sidebar_mode = sidebar_mode;
        self
    }

    /// Returns `self` with `dismissed_remote_panes` set for fluent builder chaining alongside `capture_persisted_sessions`.
    pub fn with_dismissed_remote_panes(
        mut self,
        dismissed_remote_panes: BTreeMap<HostId, BTreeSet<String>>,
    ) -> Self {
        self.dismissed_remote_panes = dismissed_remote_panes;
        self
    }
}

/// Records `tmux_pane_id` as explicitly dismissed on `host_id`, ignoring blank pane identifiers.
pub fn record_dismissed_remote_pane(
    dismissed: &mut BTreeMap<HostId, BTreeSet<String>>,
    host_id: HostId,
    tmux_pane_id: impl Into<String>,
) -> bool {
    let raw = tmux_pane_id.into();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    dismissed
        .entry(host_id)
        .or_default()
        .insert(trimmed.to_string())
}

/// Clears `tmux_pane_id` from `host_id`'s dismissed set, removing the Host entry when empty.
pub fn clear_dismissed_remote_pane(
    dismissed: &mut BTreeMap<HostId, BTreeSet<String>>,
    host_id: &HostId,
    tmux_pane_id: &str,
) -> bool {
    let trimmed = tmux_pane_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some(panes) = dismissed.get_mut(host_id) else {
        return false;
    };
    let removed = panes.remove(trimmed);
    if panes.is_empty() {
        dismissed.remove(host_id);
    }
    removed
}

/// Returns `true` when `(host_id, tmux_pane_id)` is recorded in `dismissed`.
pub fn is_remote_pane_dismissed(
    dismissed: &BTreeMap<HostId, BTreeSet<String>>,
    host_id: &HostId,
    tmux_pane_id: &str,
) -> bool {
    let trimmed = tmux_pane_id.trim();
    !trimmed.is_empty()
        && dismissed
            .get(host_id)
            .is_some_and(|panes| panes.contains(trimmed))
}

/// Returns `true` when a discovered remote `tmux` pane should be auto-adopted into the Sidebar.
///
/// Panes matching a saved `sessions.json` entry always reattach. Otherwise, panes explicitly
/// dismissed by the user or belonging to a remote Host that already has a saved roster in
/// `sessions.json` stay unattached for on-demand attach instead of flooding the Sidebar.
pub fn should_auto_adopt_discovered_remote_pane(
    host_id: &HostId,
    tmux_pane_id: &str,
    matches_persisted_session: bool,
    hosts_with_saved_roster: &HashSet<HostId>,
    dismissed_remote_panes: &BTreeMap<HostId, BTreeSet<String>>,
) -> bool {
    if matches_persisted_session {
        return true;
    }
    if is_remote_pane_dismissed(dismissed_remote_panes, host_id, tmux_pane_id) {
        return false;
    }
    !hosts_with_saved_roster.contains(host_id)
}

/// Typed errors returned when loading, parsing, or atomically saving `sessions.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionPersistenceError {
    /// Input JSON was malformed or violated the `sessions.json` schema.
    Parse(String),
    /// Schema `version` number is not supported by this build.
    UnsupportedVersion(u64),
    /// Filesystem I/O failed while reading or atomically writing `sessions.json`.
    Io {
        /// Short description of the filesystem step that failed.
        context: String,
        /// Underlying OS error string.
        message: String,
    },
}

impl SessionPersistenceError {
    /// Wraps a `std::io::Error` with its failing filesystem step description.
    fn io(context: impl Into<String>, err: &std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            message: err.to_string(),
        }
    }
}

impl fmt::Display for SessionPersistenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(message) => write!(f, "invalid sessions.json: {message}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported sessions.json schema version {version}")
            }
            Self::Io { context, message } => {
                write!(f, "sessions.json I/O failed ({context}): {message}")
            }
        }
    }
}

impl std::error::Error for SessionPersistenceError {}

/// Computes the canonical macOS Application Support path for `sessions.json` under `home_dir`.
pub fn default_sessions_state_path(home_dir: &Path) -> PathBuf {
    home_dir.join(DEFAULT_SESSIONS_STATE_RELATIVE_PATH)
}

/// Serializes `state` into compact RFC 8259 JSON with a trailing newline using `owo_mux_core::json`.
pub fn serialize_sessions_state(state: &PersistedSessionsState) -> String {
    let sessions_json = state
        .sessions
        .iter()
        .map(persisted_session_to_json)
        .collect();

    let mut root = BTreeMap::new();
    root.insert(
        "version".into(),
        JsonValue::Integer(i64::from(SESSIONS_SCHEMA_VERSION)),
    );
    root.insert(
        "sidebar_mode".into(),
        JsonValue::String(state.sidebar_mode.as_str().into()),
    );
    root.insert("sessions".into(), JsonValue::Array(sessions_json));
    if !state.folders.is_empty() {
        let folders_json = state.folders.iter().map(session_folder_to_json).collect();
        root.insert("folders".into(), JsonValue::Array(folders_json));
    }
    let mut dismissed_obj = BTreeMap::new();
    for (host_id, panes) in &state.dismissed_remote_panes {
        let encoded_panes: Vec<JsonValue> = panes
            .iter()
            .map(|pane_id| pane_id.trim())
            .filter(|pane_id| !pane_id.is_empty())
            .map(|pane_id| JsonValue::String(pane_id.to_string()))
            .collect();
        if !encoded_panes.is_empty() {
            dismissed_obj.insert(host_id.to_string(), JsonValue::Array(encoded_panes));
        }
    }
    if !dismissed_obj.is_empty() {
        root.insert(
            "dismissed_remote_panes".into(),
            JsonValue::Object(dismissed_obj),
        );
    }

    let mut serialized = JsonValue::Object(root).to_json_string();
    serialized.push('\n');
    serialized
}

/// Parses and validates a `sessions.json` document into a `PersistedSessionsState`.
/// A webview entry with an unknown target (a downgrade, stricter path rules) is dropped alone, so it never costs every saved Session.
pub fn parse_sessions_state(
    input: &str,
) -> Result<PersistedSessionsState, SessionPersistenceError> {
    if input.len() > MAX_SESSIONS_STATE_BYTES {
        return Err(SessionPersistenceError::Parse(format!(
            "sessions.json exceeds maximum {MAX_SESSIONS_STATE_BYTES} bytes"
        )));
    }
    let parsed =
        parse_json(input).map_err(|err| SessionPersistenceError::Parse(err.to_string()))?;
    let Some(root) = parsed.as_object() else {
        return Err(SessionPersistenceError::Parse(
            "root value must be a JSON object".into(),
        ));
    };

    let version = root
        .get("version")
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| {
            SessionPersistenceError::Parse("missing or invalid integer `version` field".into())
        })?;
    if version != u64::from(SESSIONS_SCHEMA_VERSION) {
        return Err(SessionPersistenceError::UnsupportedVersion(version));
    }

    let sidebar_mode = match root.get("sidebar_mode") {
        None | Some(JsonValue::Null) => SidebarMode::Expanded,
        Some(JsonValue::String(raw)) => {
            SidebarMode::from_wire_str(raw).unwrap_or(SidebarMode::Expanded)
        }
        Some(_) => {
            return Err(SessionPersistenceError::Parse(
                "sidebar_mode must be a string or null".into(),
            ));
        }
    };

    let folders = parse_persisted_folders(root.get("folders"))?;
    let valid_folder_ids: HashSet<&str> = folders.iter().map(|folder| folder.id.as_str()).collect();

    let raw_sessions = root
        .get("sessions")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| {
            SessionPersistenceError::Parse("missing or invalid array `sessions` field".into())
        })?;
    if raw_sessions.len() > MAX_PERSISTED_SESSIONS {
        return Err(SessionPersistenceError::Parse(format!(
            "sessions array exceeds maximum {MAX_PERSISTED_SESSIONS} entries"
        )));
    }

    let mut sessions = Vec::with_capacity(raw_sessions.len());
    let mut seen_active = false;
    for (index, item) in raw_sessions.iter().enumerate() {
        if let Some(raw) = item.get("webview")
            && !matches!(raw, JsonValue::Null)
            && OwOUiWebViewTarget::from_json(raw).is_none()
        {
            eprintln!("owo-mux dropping persisted session {index}: invalid webview target");
            continue;
        }
        if let Some(raw) = item.get("built_in_webview")
            && !matches!(raw, JsonValue::Null)
            && MuxBuiltInSurface::from_json(raw).is_none()
        {
            eprintln!(
                "owo-mux dropping persisted session {index}: invalid built_in_webview surface"
            );
            continue;
        }
        let mut session = parse_persisted_session(item, index)?;
        if let Some(folder_id) = session.folder_id.as_deref()
            && !valid_folder_ids.contains(folder_id)
        {
            session.folder_id = None;
        }
        if session.active {
            if seen_active {
                session.active = false;
            } else {
                seen_active = true;
            }
        }
        sessions.push(session);
    }

    let dismissed_remote_panes = parse_dismissed_remote_panes(root.get("dismissed_remote_panes"))?;

    Ok(PersistedSessionsState {
        sessions,
        folders,
        sidebar_mode,
        dismissed_remote_panes,
    })
}

/// Derives the 1-release legacy fallback path (`.../Library/Application Support/owo-mux/...`)
/// when `canonical_path` targets the canonical `.../Library/Application Support/owo/mux` hierarchy.
///
/// Returns `None` for arbitrary or test paths outside `Library/Application Support/owo/mux`.
pub fn legacy_app_support_fallback_path(canonical_path: &Path) -> Option<PathBuf> {
    let components: Vec<std::path::Component<'_>> = canonical_path.components().collect();
    let needle = ["Library", "Application Support", "owo", "mux"];
    if components.len() < needle.len() {
        return None;
    }
    let match_start = (0..=components.len() - needle.len()).rev().find(|&start| {
        needle.iter().enumerate().all(|(offset, expected)| {
            matches!(
                components[start + offset],
                std::path::Component::Normal(part) if part == std::ffi::OsStr::new(expected)
            )
        })
    })?;

    let mut fallback = PathBuf::new();
    for component in &components[..match_start + 2] {
        fallback.push(component.as_os_str());
    }
    fallback.push("owo-mux");
    for component in &components[match_start + needle.len()..] {
        fallback.push(component.as_os_str());
    }
    Some(fallback)
}

/// Reads a regular non-symlink UTF-8 text file at `path`, returning `Ok(None)` when absent.
pub(crate) fn read_regular_text_file_if_exists(
    path: &Path,
    label: &str,
) -> Result<Option<String>, (String, std::io::Error)> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err((format!("stat {}", path.display()), err)),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err((
            format!("open {}", path.display()),
            std::io::Error::new(
                ErrorKind::InvalidInput,
                format!("{label} must be a regular file, not a symlink"),
            ),
        ));
    }

    let mut open_options = OpenOptions::new();
    open_options.read(true);
    #[cfg(target_os = "macos")]
    {
        open_options.custom_flags(MACOS_O_NOFOLLOW | MACOS_O_NONBLOCK);
    }
    let mut file = match open_options.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err((format!("open {}", path.display()), err)),
    };
    let opened_meta = file
        .metadata()
        .map_err(|err| (format!("fstat {}", path.display()), err))?;
    if !opened_meta.file_type().is_file() {
        return Err((
            format!("fstat {}", path.display()),
            std::io::Error::new(
                ErrorKind::InvalidInput,
                format!("{label} must be a regular file"),
            ),
        ));
    }
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .map_err(|err| (format!("read {}", path.display()), err))?;
    Ok(Some(contents))
}

/// Loads and parses `sessions.json` from `path`, falling back for 1 release to
/// `~/Library/Application Support/owo-mux/sessions.json` when `path` is canonical and absent (`PROG-074`).
pub fn load_sessions_state(
    path: &Path,
) -> Result<Option<PersistedSessionsState>, SessionPersistenceError> {
    match load_sessions_state_exact(path)? {
        Some(state) => Ok(Some(state)),
        None => match legacy_app_support_fallback_path(path) {
            Some(legacy_path) => load_sessions_state_exact(&legacy_path),
            None => Ok(None),
        },
    }
}

/// Loads and parses `sessions.json` from an exact `path`, rejecting symlinks, non-regular files, and oversized payloads.
fn load_sessions_state_exact(
    path: &Path,
) -> Result<Option<PersistedSessionsState>, SessionPersistenceError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(SessionPersistenceError::io(
                format!("stat {}", path.display()),
                &err,
            ));
        }
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(SessionPersistenceError::io(
            format!("open {}", path.display()),
            &std::io::Error::new(
                ErrorKind::InvalidInput,
                "sessions.json must be a regular file, not a symlink",
            ),
        ));
    }
    if meta.len() > MAX_SESSIONS_STATE_BYTES as u64 {
        return Err(SessionPersistenceError::Parse(format!(
            "sessions.json exceeds maximum {MAX_SESSIONS_STATE_BYTES} bytes"
        )));
    }

    let mut open_options = OpenOptions::new();
    open_options.read(true);
    #[cfg(target_os = "macos")]
    {
        open_options.custom_flags(MACOS_O_NOFOLLOW | MACOS_O_NONBLOCK);
    }
    let file = match open_options.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(SessionPersistenceError::io(
                format!("open {}", path.display()),
                &err,
            ));
        }
    };
    let opened_meta = file
        .metadata()
        .map_err(|err| SessionPersistenceError::io(format!("fstat {}", path.display()), &err))?;
    if !opened_meta.file_type().is_file() {
        return Err(SessionPersistenceError::io(
            format!("fstat {}", path.display()),
            &std::io::Error::new(
                ErrorKind::InvalidInput,
                "sessions.json must be a regular file",
            ),
        ));
    }
    if opened_meta.len() > MAX_SESSIONS_STATE_BYTES as u64 {
        return Err(SessionPersistenceError::Parse(format!(
            "sessions.json exceeds maximum {MAX_SESSIONS_STATE_BYTES} bytes"
        )));
    }

    let read_limit = (MAX_SESSIONS_STATE_BYTES as u64).saturating_add(1);
    let mut bytes = Vec::new();
    file.take(read_limit)
        .read_to_end(&mut bytes)
        .map_err(|err| SessionPersistenceError::io(format!("read {}", path.display()), &err))?;
    if bytes.len() > MAX_SESSIONS_STATE_BYTES {
        return Err(SessionPersistenceError::Parse(format!(
            "sessions.json exceeds maximum {MAX_SESSIONS_STATE_BYTES} bytes"
        )));
    }
    let raw = String::from_utf8(bytes)
        .map_err(|err| SessionPersistenceError::Parse(format!("invalid UTF-8: {err}")))?;
    parse_sessions_state(&raw).map(Some)
}

/// Creates `dir` with `0o700` on Unix or validates an existing non-symlink directory, tightening to `0o700` when `tighten_existing` is true.
fn create_or_tighten_private_dir(
    dir: &Path,
    tighten_existing: bool,
    skip_shared: bool,
) -> Result<(), (String, std::io::Error)> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        builder.mode(PRIVATE_DIR_MODE);
    }
    match builder.create(dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(dir)
                .map_err(|meta_err| (format!("stat {}", dir.display()), meta_err))?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err((
                    format!("create {}", dir.display()),
                    std::io::Error::new(
                        ErrorKind::InvalidInput,
                        "parent path exists and is not a real directory",
                    ),
                ));
            }
            #[cfg(unix)]
            if tighten_existing {
                use std::os::unix::fs::PermissionsExt;
                let mode = meta.permissions().mode();
                let is_shared_sticky = skip_shared && (mode & 0o1000) != 0;
                let is_user_home = skip_shared
                    && std::env::var_os("HOME").is_some_and(|home| Path::new(&home) == dir);
                if !is_shared_sticky && !is_user_home && (mode & 0o777) != PRIVATE_DIR_MODE {
                    fs::set_permissions(dir, fs::Permissions::from_mode(PRIVATE_DIR_MODE))
                        .map_err(|perm_err| (format!("chmod 0700 {}", dir.display()), perm_err))?;
                }
            }
            Ok(())
        }
        Err(err) => Err((format!("create {}", dir.display()), err)),
    }
}

/// Ensures `dir` exists as a non-symlink directory, enforcing `0o700` on `owo`, `owo/mux`, and every
/// private descendant under `.../Library/Application Support/owo/...` without modifying `Application Support`
/// or pre-existing non-OwO directories (such as `~/.claude`).
pub fn ensure_private_directory(dir: &Path) -> Result<(), (String, std::io::Error)> {
    ensure_private_directory_inner(dir, false)
}

/// Like `ensure_private_directory`, also tightening pre-existing dedicated non-OwO directories (such as custom
/// control socket parent directories) to `0o700` while skipping shared sticky directories and `$HOME`.
pub fn ensure_private_directory_strict(dir: &Path) -> Result<(), (String, std::io::Error)> {
    ensure_private_directory_inner(dir, true)
}

fn ensure_private_directory_inner(
    dir: &Path,
    tighten_non_owo_existing: bool,
) -> Result<(), (String, std::io::Error)> {
    let components: Vec<std::path::Component<'_>> = dir.components().collect();
    if components
        .iter()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err((
            format!("validate {}", dir.display()),
            std::io::Error::new(
                ErrorKind::InvalidInput,
                "private directory path must not contain `..` traversal",
            ),
        ));
    }
    let owo_needle = ["Library", "Application Support", "owo"];
    let owo_start = (components.len() >= owo_needle.len())
        .then(|| {
            (0..=components.len() - owo_needle.len())
                .rev()
                .find(|&start| {
                    owo_needle.iter().enumerate().all(|(offset, expected)| {
                        matches!(
                            components[start + offset],
                            std::path::Component::Normal(part) if part == std::ffi::OsStr::new(expected)
                        )
                    })
                })
        })
        .flatten();

    if let Some(match_start) = owo_start {
        let mut cursor = PathBuf::new();
        for component in &components[..match_start + 2] {
            cursor.push(component.as_os_str());
        }
        if !cursor.as_os_str().is_empty() {
            fs::create_dir_all(&cursor)
                .map_err(|err| (format!("create {}", cursor.display()), err))?;
        }
        for component in &components[match_start + 2..] {
            cursor.push(component.as_os_str());
            create_or_tighten_private_dir(&cursor, true, false)?;
        }
        return Ok(());
    }

    if let Some(grandparent) = dir.parent()
        && !grandparent.as_os_str().is_empty()
    {
        fs::create_dir_all(grandparent)
            .map_err(|err| (format!("create {}", grandparent.display()), err))?;
    }
    create_or_tighten_private_dir(dir, tighten_non_owo_existing, true)
}

/// Writes raw `payload` bytes atomically to `path` via a same-directory temporary file (`0o600`), `sync_all`, and `rename`.
pub(crate) fn write_bytes_file_atomic(
    path: &Path,
    payload: &[u8],
) -> Result<(), (String, std::io::Error)> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| {
            (
                format!("resolve parent of {}", path.display()),
                std::io::Error::new(ErrorKind::InvalidInput, "path has no parent directory"),
            )
        })?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| {
            (
                format!("resolve file name of {}", path.display()),
                std::io::Error::new(ErrorKind::InvalidInput, "path has no valid file name"),
            )
        })?;
    ensure_private_directory(parent)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
            return Err((
                format!("stat {}", path.display()),
                std::io::Error::new(
                    ErrorKind::InvalidInput,
                    "refusing to overwrite symlink or non-regular target",
                ),
            ));
        }
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err((format!("stat {}", path.display()), err)),
    }

    let seq = NEXT_TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let mut open_options = OpenOptions::new();
    open_options.write(true).create_new(true);
    #[cfg(unix)]
    {
        open_options.mode(SESSIONS_FILE_MODE);
    }
    let mut file = open_options
        .open(&tmp_path)
        .map_err(|err| (format!("create temp {}", tmp_path.display()), err))?;

    let write_result = (|| -> Result<(), (String, std::io::Error)> {
        file.write_all(payload)
            .map_err(|err| (format!("write temp {}", tmp_path.display()), err))?;
        file.sync_all()
            .map_err(|err| (format!("sync temp {}", tmp_path.display()), err))?;
        drop(file);
        fs::rename(&tmp_path, path).map_err(|err| {
            (
                format!("rename {} -> {}", tmp_path.display(), path.display()),
                err,
            )
        })
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_result
}

/// Writes UTF-8 `payload` atomically to `path` via a same-directory temporary file (`0o600`), `sync_all`, and `rename`.
pub fn write_text_file_atomic(path: &Path, payload: &str) -> Result<(), (String, std::io::Error)> {
    write_bytes_file_atomic(path, payload.as_bytes())
}

/// Writes `state` atomically to `path` via a same-directory temporary file (`0o600`), `sync_all`, and `rename`.
pub fn save_sessions_state_atomic(
    path: &Path,
    state: &PersistedSessionsState,
) -> Result<(), SessionPersistenceError> {
    let payload = serialize_sessions_state(state);
    write_text_file_atomic(path, &payload)
        .map_err(|(context, err)| SessionPersistenceError::io(context, &err))
}

/// Validates a persisted local `working_directory` against `dir_exists`, falling back to `home_dir` if missing.
pub fn resolve_restored_working_directory<F>(
    saved_dir: Option<&str>,
    home_dir: Option<&str>,
    dir_exists: F,
) -> Option<String>
where
    F: Fn(&Path) -> bool,
{
    let raw_saved = saved_dir?;
    let normalized_home = home_dir.and_then(decode_working_directory_path);
    if let Some(candidate) = expand_saved_dir(raw_saved, normalized_home.as_deref())
        && dir_exists(Path::new(&candidate))
    {
        return Some(candidate);
    }
    normalized_home.filter(|home| dir_exists(Path::new(home)))
}

/// Snapshots all live Sessions in display order plus still-unadopted remote metadata entries.
pub fn capture_persisted_sessions<F>(
    controller: &CockpitController,
    buddies: &BuddyStateController,
    pending_remote: &[PersistedSession],
    tmux_pane_lookup: F,
) -> PersistedSessionsState
where
    F: Fn(SessionId) -> Option<String>,
{
    let empty_slots = HashMap::new();
    capture_persisted_sessions_inner(
        controller,
        buddies,
        pending_remote.iter().enumerate(),
        pending_remote.len(),
        &empty_slots,
        tmux_pane_lookup,
    )
}

/// Snapshots all live Sessions plus still-unadopted remote metadata entries, interleaving
/// live and pending entries by their saved `sessions.json` slot indices when `live_saved_slots`
/// is non-empty so mid-startup saves never scramble the user's persisted Sidebar order.
pub fn capture_persisted_sessions_preserving_order<F>(
    controller: &CockpitController,
    buddies: &BuddyStateController,
    pending_remote: &[(usize, PersistedSession)],
    live_saved_slots: &HashMap<SessionId, usize>,
    tmux_pane_lookup: F,
) -> PersistedSessionsState
where
    F: Fn(SessionId) -> Option<String>,
{
    capture_persisted_sessions_inner(
        controller,
        buddies,
        pending_remote.iter().map(|(slot, entry)| (*slot, entry)),
        pending_remote.len(),
        live_saved_slots,
        tmux_pane_lookup,
    )
}

/// Shared implementation projecting live and pending Sessions with optional saved-slot interleaving (`RULE-027`).
fn capture_persisted_sessions_inner<'a, I, F>(
    controller: &CockpitController,
    buddies: &BuddyStateController,
    pending_remote: I,
    pending_len_hint: usize,
    live_saved_slots: &HashMap<SessionId, usize>,
    tmux_pane_lookup: F,
) -> PersistedSessionsState
where
    I: IntoIterator<Item = (usize, &'a PersistedSession)>,
    F: Fn(SessionId) -> Option<String>,
{
    let active_id = controller.active_session_id();
    let initial_capacity = controller
        .sessions()
        .len()
        .checked_add(pending_len_hint)
        .unwrap_or(controller.sessions().len());
    let mut ordered_entries: Vec<((usize, u8, usize), PersistedSession)> =
        Vec::with_capacity(initial_capacity);
    let mut live_remote_panes: HashSet<(HostId, String)> = HashSet::new();
    let mut has_live_active = false;
    let preserve_saved_slots = !live_saved_slots.is_empty();

    let folders = controller.folders().to_vec();
    let valid_folder_ids: HashSet<&str> = folders.iter().map(|folder| folder.id.as_str()).collect();

    for (live_index, session) in controller.sessions().iter().enumerate() {
        if session.is_external_app() && !session.is_adopted_external_app() {
            continue;
        }
        let is_active = active_id == Some(session.id);
        has_live_active |= is_active;
        let tmux_pane_id = tmux_pane_lookup(session.id);
        if let Some(pane_id) = tmux_pane_id.as_ref() {
            live_remote_panes.insert((session.host_id.clone(), pane_id.clone()));
        }
        let buddy = controller.buddy_for_session(session.id);
        let buddy_icon = buddies.icon_override(session.id);
        let buddy_species = buddies.species_override(session.id);
        let custom_buddy_id = buddies
            .custom_character_override_id(session.id)
            .map(ToString::to_string);
        let buddy_note = buddies
            .note_override(session.id)
            .map(ToString::to_string)
            .or_else(|| buddy.and_then(|entry| entry.note.clone()));
        let folder_id = session
            .folder_id
            .as_deref()
            .filter(|id| valid_folder_ids.contains(id))
            .map(ToString::to_string);

        let sort_key = if preserve_saved_slots {
            let slot = live_saved_slots
                .get(&session.id)
                .copied()
                .unwrap_or(usize::MAX);
            (slot, 0u8, live_index)
        } else {
            (0usize, 0u8, live_index)
        };

        ordered_entries.push((
            sort_key,
            PersistedSession {
                host_id: session.host_id.clone(),
                title: session
                    .adopted_prior_title
                    .clone()
                    .unwrap_or_else(|| session.title.clone()),
                user_named: session.user_named,
                working_directory: session.working_directory.clone(),
                linked_ticket_id: session.linked_ticket_id.clone(),
                buddy_species,
                buddy_icon,
                custom_buddy_id,
                buddy_note,
                active: is_active,
                tmux_pane_id,
                folder_id,
                agent_profile: session.agent_profile.clone(),
                webview: session.webview.clone(),
                built_in_webview: session.built_in_webview,
                is_helper: session.is_helper,
            },
        ));
    }

    let mut seen_pending_active = has_live_active;
    for (pending_index, (saved_slot, remote)) in pending_remote.into_iter().enumerate() {
        let Some(pane_id) = remote.tmux_pane_id.as_ref() else {
            continue;
        };
        if !live_remote_panes.insert((remote.host_id.clone(), pane_id.clone())) {
            continue;
        }
        let mut preserved = remote.clone();
        if let Some(folder_id) = preserved.folder_id.as_deref()
            && !valid_folder_ids.contains(folder_id)
        {
            preserved.folder_id = None;
        }
        if preserved.active {
            if seen_pending_active {
                preserved.active = false;
            } else {
                seen_pending_active = true;
            }
        }
        let sort_key = if preserve_saved_slots {
            (saved_slot, 1u8, pending_index)
        } else {
            (1usize, 1u8, pending_index)
        };
        ordered_entries.push((sort_key, preserved));
    }

    if preserve_saved_slots {
        ordered_entries.sort_by_key(|(key, _)| *key);
    }

    let sessions = ordered_entries
        .into_iter()
        .map(|(_, entry)| entry)
        .collect();

    PersistedSessionsState {
        sessions,
        folders,
        sidebar_mode: SidebarMode::Expanded,
        dismissed_remote_panes: BTreeMap::new(),
    }
}

/// Computes the target display index for a newly adopted `tmux` Session carrying `saved_slot`
/// from `sessions.json` so multi-host async adoption reconstructs the exact saved Sidebar order
/// with brand-new unsaved Sessions appended after saved ones.
///
/// Returns `Some(target_index)` when `adopted_session_id` should move earlier in `sessions`,
/// or `None` when it is already positioned in order or unknown.
pub fn persisted_adoption_target_index(
    sessions: &[Session],
    adopted_session_id: SessionId,
    saved_slot: usize,
    live_saved_slots: &HashMap<SessionId, usize>,
) -> Option<usize> {
    let current_index = sessions
        .iter()
        .position(|session| session.id == adopted_session_id)?;
    sessions
        .iter()
        .enumerate()
        .take(current_index)
        .find(|(_, other)| match live_saved_slots.get(&other.id) {
            Some(&other_slot) => other_slot > saved_slot,
            None => true,
        })
        .map(|(index, _)| index)
}

/// Removes and returns the persisted remote metadata matching `(host_id, tmux_pane_id)`, if present.
pub fn take_matching_persisted_remote(
    pending_remote: &mut Vec<PersistedSession>,
    host_id: &HostId,
    tmux_pane_id: &str,
) -> Option<PersistedSession> {
    let position = pending_remote.iter().position(|entry| {
        &entry.host_id == host_id && entry.tmux_pane_id.as_deref() == Some(tmux_pane_id)
    })?;
    Some(pending_remote.remove(position))
}

/// Restores saved cross-pack Buddy icon (taking priority over legacy `buddy_species`), linked Ticket,
/// and Buddy note metadata onto a newly spawned or adopted Session.
pub fn apply_restored_session_metadata<S, T>(
    runtime: &mut CockpitRuntime<S, T>,
    buddies: &mut BuddyStateController,
    session_id: SessionId,
    persisted: &PersistedSession,
) -> Result<(), CoreError>
where
    S: SessionBackend,
    T: TerminalBackend,
{
    if runtime.controller().session(session_id).is_none() {
        return Err(CoreError::UnknownSession(session_id));
    }

    if let Some(icon) = persisted.buddy_icon {
        buddies.set_icon_override(session_id, icon);
    } else if let Some(species) = persisted.buddy_species {
        let default_species = runtime
            .controller()
            .buddy_for_session(session_id)
            .map(|buddy| buddy.species);
        if default_species != Some(species) {
            buddies.set_species_override(session_id, species);
        }
    }

    if let Some(ticket_id) = persisted.linked_ticket_id.clone() {
        runtime.link_session_to_ticket(session_id, ticket_id, persisted.buddy_note.clone())?;
    } else if let Some(note) = persisted.buddy_note.clone()
        && let Err(err) = buddies.set_note(session_id, Some(note))
    {
        eprintln!("owo-mux ignoring invalid persisted buddy note for {session_id}: {err}");
    }

    if let Some(folder_id) = persisted.folder_id.as_deref()
        && runtime.controller().folder(folder_id).is_some()
    {
        runtime.set_session_folder(session_id, Some(folder_id))?;
    }

    if let Some(agent_profile) = persisted.agent_profile.clone()
        && let Err(err) = runtime.set_session_agent_profile(session_id, Some(agent_profile))
    {
        eprintln!("owo-mux ignoring invalid persisted agent profile: {err}");
    }

    if persisted.user_named {
        runtime.rename_session(session_id, persisted.title.clone())?;
    } else {
        runtime.recover_clobbered_persisted_session_title(
            session_id,
            &persisted.title,
            persisted.working_directory.as_deref(),
        )?;
    }

    if persisted.is_helper {
        runtime.set_session_helper(session_id, true)?;
    }

    Ok(())
}

/// Serializes one `PersistedSession` into a deterministic `JsonValue::Object`.
fn persisted_session_to_json(session: &PersistedSession) -> JsonValue {
    let mut map = BTreeMap::new();
    map.insert(
        "host_id".into(),
        JsonValue::String(session.host_id.to_string()),
    );
    map.insert("title".into(), JsonValue::String(session.title.clone()));
    map.insert(
        "working_directory".into(),
        optional_string_to_json(session.working_directory.as_deref()),
    );
    map.insert(
        "linked_ticket_id".into(),
        optional_string_to_json(session.linked_ticket_id.as_ref().map(TicketId::as_str)),
    );
    map.insert(
        "buddy_species".into(),
        optional_string_to_json(session.buddy_species.map(BuddySpecies::slug)),
    );
    let buddy_icon_wire = session.buddy_icon.map(BuddyIconId::wire_id);
    map.insert(
        "buddy_icon".into(),
        optional_string_to_json(buddy_icon_wire.as_deref()),
    );
    if let Some(custom_id) = session.custom_buddy_id.as_deref() {
        map.insert(
            "custom_buddy_id".into(),
            JsonValue::String(custom_id.to_string()),
        );
    }
    map.insert(
        "buddy_note".into(),
        optional_string_to_json(session.buddy_note.as_deref()),
    );
    map.insert("active".into(), JsonValue::Bool(session.active));
    if session.user_named {
        map.insert("user_named".into(), JsonValue::Bool(true));
    }
    if session.is_helper {
        map.insert("is_helper".into(), JsonValue::Bool(true));
    }
    map.insert(
        "tmux_pane_id".into(),
        optional_string_to_json(session.tmux_pane_id.as_deref()),
    );
    map.insert(
        "folder_id".into(),
        optional_string_to_json(session.folder_id.as_deref()),
    );
    if let Some(agent_profile) = session.agent_profile.as_deref() {
        map.insert(
            "agent_profile".into(),
            JsonValue::String(agent_profile.to_string()),
        );
    }
    if let Some(webview) = &session.webview {
        map.insert("webview".into(), webview.to_json());
    }
    if let Some(built_in_webview) = session.built_in_webview {
        map.insert("built_in_webview".into(), built_in_webview.to_json());
    }
    JsonValue::Object(map)
}

/// Serializes one `SessionFolder` into a deterministic `JsonValue::Object`.
fn session_folder_to_json(folder: &SessionFolder) -> JsonValue {
    let mut map = BTreeMap::new();
    map.insert("id".into(), JsonValue::String(folder.id.clone()));
    map.insert("name".into(), JsonValue::String(folder.name.clone()));
    map.insert("collapsed".into(), JsonValue::Bool(folder.collapsed));
    JsonValue::Object(map)
}

/// Parses optional `"folders"` array (`[{ "id", "name", "collapsed" }]`) backward-compatibly when missing or `null`, deduplicating IDs.
fn parse_persisted_folders(
    value: Option<&JsonValue>,
) -> Result<Vec<SessionFolder>, SessionPersistenceError> {
    let Some(raw) = value else {
        return Ok(Vec::new());
    };
    if matches!(raw, JsonValue::Null) {
        return Ok(Vec::new());
    }
    let Some(items) = raw.as_array() else {
        return Err(SessionPersistenceError::Parse(
            "folders must be an array or null".into(),
        ));
    };
    if items.len() > MAX_PERSISTED_FOLDERS {
        return Err(SessionPersistenceError::Parse(format!(
            "folders array exceeds maximum {MAX_PERSISTED_FOLDERS} entries"
        )));
    }

    let mut folders = Vec::with_capacity(items.len());
    let mut seen_ids = HashSet::new();
    for (index, item) in items.iter().enumerate() {
        let Some(map) = item.as_object() else {
            return Err(SessionPersistenceError::Parse(format!(
                "folders[{index}] must be a JSON object"
            )));
        };
        let Some(raw_id) = map.get("id").and_then(JsonValue::as_str) else {
            return Err(SessionPersistenceError::Parse(format!(
                "folders[{index}].id must be a non-empty string"
            )));
        };
        let id = raw_id.trim();
        if id.is_empty()
            || id.len() > MAX_FOLDER_ID_BYTES
            || id.bytes().any(|byte| byte.is_ascii_control())
        {
            return Err(SessionPersistenceError::Parse(format!(
                "folders[{index}].id must be non-empty, <= {MAX_FOLDER_ID_BYTES} bytes, and free of control characters"
            )));
        }
        let Some(raw_name) = map.get("name").and_then(JsonValue::as_str) else {
            return Err(SessionPersistenceError::Parse(format!(
                "folders[{index}].name must be a non-empty string"
            )));
        };
        let sanitized_name = sanitize_folder_name(raw_name);
        if sanitized_name.is_empty() {
            return Err(SessionPersistenceError::Parse(format!(
                "folders[{index}].name cannot be empty"
            )));
        }
        let collapsed = match map.get("collapsed") {
            None | Some(JsonValue::Null) => false,
            Some(JsonValue::Bool(flag)) => *flag,
            Some(_) => {
                return Err(SessionPersistenceError::Parse(format!(
                    "folders[{index}].collapsed must be a boolean"
                )));
            }
        };
        if seen_ids.insert(id.to_string()) {
            folders.push(SessionFolder {
                id: id.to_string(),
                name: sanitized_name,
                collapsed,
            });
        }
    }
    Ok(folders)
}

/// Parses optional `"dismissed_remote_panes"` (`{ "<host_id>": ["%1", ...] }`) with backward compatibility when missing or `null`.
fn parse_dismissed_remote_panes(
    value: Option<&JsonValue>,
) -> Result<BTreeMap<HostId, BTreeSet<String>>, SessionPersistenceError> {
    let Some(raw) = value else {
        return Ok(BTreeMap::new());
    };
    if matches!(raw, JsonValue::Null) {
        return Ok(BTreeMap::new());
    }
    let Some(hosts_map) = raw.as_object() else {
        return Err(SessionPersistenceError::Parse(
            "dismissed_remote_panes must be an object or null".into(),
        ));
    };

    let mut parsed: BTreeMap<HostId, BTreeSet<String>> = BTreeMap::new();
    for (raw_host_id, raw_panes) in hosts_map {
        let trimmed_host = raw_host_id.trim();
        if trimmed_host.is_empty() {
            return Err(SessionPersistenceError::Parse(
                "dismissed_remote_panes host key cannot be empty".into(),
            ));
        }
        let Some(pane_values) = raw_panes.as_array() else {
            return Err(SessionPersistenceError::Parse(format!(
                "dismissed_remote_panes[{trimmed_host}] must be an array of strings"
            )));
        };
        let mut host_panes = BTreeSet::new();
        for (pane_index, raw_pane) in pane_values.iter().enumerate() {
            let Some(pane_str) = raw_pane.as_str() else {
                return Err(SessionPersistenceError::Parse(format!(
                    "dismissed_remote_panes[{trimmed_host}][{pane_index}] must be a string"
                )));
            };
            let trimmed_pane = pane_str.trim();
            if !trimmed_pane.is_empty() {
                host_panes.insert(trimmed_pane.to_string());
            }
        }
        if !host_panes.is_empty() {
            parsed
                .entry(HostId::new(trimmed_host))
                .or_default()
                .extend(host_panes);
        }
    }
    Ok(parsed)
}

/// Converts an optional string slice into `JsonValue::String` or `JsonValue::Null`.
fn optional_string_to_json(value: Option<&str>) -> JsonValue {
    match value {
        Some(text) => JsonValue::String(text.to_string()),
        None => JsonValue::Null,
    }
}

/// Parses and validates one entry from `sessions[index]` in `sessions.json`, returning `SessionPersistenceError::Parse` on schema violations.
fn parse_persisted_session(
    value: &JsonValue,
    index: usize,
) -> Result<PersistedSession, SessionPersistenceError> {
    let Some(map) = value.as_object() else {
        return Err(SessionPersistenceError::Parse(format!(
            "sessions[{index}] must be a JSON object"
        )));
    };

    let host_id = require_non_empty_string(map, "host_id", index)?;
    let title = require_non_empty_string(map, "title", index)?;
    let working_directory = parse_optional_string(map, "working_directory", index)?;
    let linked_ticket_id =
        parse_optional_string(map, "linked_ticket_id", index)?.map(TicketId::new);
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
    let custom_buddy_id = parse_optional_string(map, "custom_buddy_id", index)?
        .and_then(|raw| validate_buddy_selection_id(&raw).ok());
    let buddy_note = parse_optional_string(map, "buddy_note", index)?;
    let tmux_pane_id = parse_optional_string(map, "tmux_pane_id", index)?;
    let folder_id = parse_optional_string(map, "folder_id", index)?;
    let agent_profile = parse_optional_string(map, "agent_profile", index)?
        .filter(|candidate| is_valid_agent_id(candidate));
    let active = match map.get("active") {
        None => false,
        Some(JsonValue::Bool(flag)) => *flag,
        Some(_) => {
            return Err(SessionPersistenceError::Parse(format!(
                "sessions[{index}].active must be a boolean"
            )));
        }
    };

    let webview = match map.get("webview") {
        None | Some(JsonValue::Null) => None,
        Some(raw) => Some(OwOUiWebViewTarget::from_json(raw).ok_or_else(|| {
            SessionPersistenceError::Parse(format!(
                "sessions[{index}].webview must be {{\"surface\": <allowlisted surface>, \"path\": <route or null>}}"
            ))
        })?),
    };

    let built_in_webview = match map.get("built_in_webview") {
        None | Some(JsonValue::Null) => None,
        Some(raw) => Some(MuxBuiltInSurface::from_json(raw).ok_or_else(|| {
            SessionPersistenceError::Parse(format!(
                "sessions[{index}].built_in_webview must be an allowlisted built-in surface slug"
            ))
        })?),
    };

    let user_named = match map.get("user_named") {
        None => false,
        Some(JsonValue::Bool(flag)) => *flag,
        Some(_) => {
            return Err(SessionPersistenceError::Parse(format!(
                "sessions[{index}].user_named must be a boolean"
            )));
        }
    };

    let is_helper = match map.get("is_helper") {
        None => false,
        Some(JsonValue::Bool(flag)) => *flag,
        Some(_) => {
            return Err(SessionPersistenceError::Parse(format!(
                "sessions[{index}].is_helper must be a boolean"
            )));
        }
    };

    Ok(PersistedSession {
        host_id: HostId::new(host_id),
        title,
        user_named,
        working_directory,
        linked_ticket_id,
        buddy_species,
        buddy_icon,
        custom_buddy_id,
        buddy_note,
        active,
        tmux_pane_id,
        folder_id,
        agent_profile,
        webview,
        built_in_webview,
        is_helper,
    })
}

/// Extracts and trims a required non-empty string field `key` from `sessions[index]`, returning `SessionPersistenceError::Parse` if missing or blank.
fn require_non_empty_string(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    index: usize,
) -> Result<String, SessionPersistenceError> {
    let Some(raw) = map.get(key).and_then(JsonValue::as_str) else {
        return Err(SessionPersistenceError::Parse(format!(
            "sessions[{index}].{key} must be a non-empty string"
        )));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SessionPersistenceError::Parse(format!(
            "sessions[{index}].{key} cannot be empty"
        )));
    }
    Ok(trimmed.to_string())
}

/// Extracts an optional string field `key` from `sessions[index]`, treating missing, `null`, or blank values as `None` and non-strings as `Parse` errors.
fn parse_optional_string(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    index: usize,
) -> Result<Option<String>, SessionPersistenceError> {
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
        Some(_) => Err(SessionPersistenceError::Parse(format!(
            "sessions[{index}].{key} must be a string or null"
        ))),
    }
}

/// Expands leading `~` or `~/` using `normalized_home` and normalizes OSC 7 URIs or trailing slashes.
fn expand_saved_dir(raw_dir: &str, normalized_home: Option<&str>) -> Option<String> {
    let trimmed = raw_dir.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "~" {
        return normalized_home.map(ToString::to_string);
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = normalized_home?;
        let joined = format!("{home}/{rest}");
        return decode_working_directory_path(&joined);
    }
    decode_working_directory_path(trimmed)
}
