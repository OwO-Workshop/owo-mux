use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
#[cfg(target_os = "macos")]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use crate::agents::is_valid_agent_id;
use crate::domain::{MAX_FOLDER_NAME_CHARS, Session, SessionFolder};
use crate::error::CoreError;
use crate::host_config::{DEFAULT_LOCAL_HOST_ID, default_owo_config_dir};
use crate::json::JsonValue;
use crate::session_persistence::{ensure_private_directory_strict, write_text_file_atomic};
use crate::tickets::{
    array_brackets_balanced, parse_toml_string, parse_toml_string_array, split_toml_key_value,
    strip_toml_comment,
};

/// Current schema version written to and validated in `~/.config/owo/workspaces/<slug>.toml`.
pub const WORKSPACE_PRESET_SCHEMA_VERSION: u32 = 1;
/// Directory name under `~/.config/owo/` storing per-workspace preset TOML files.
pub const DEFAULT_WORKSPACE_PRESETS_RELATIVE_DIR: &str = "workspaces";
/// Default Host identifier used when a preset session omits `host`.
pub const DEFAULT_WORKSPACE_PRESET_HOST: &str = DEFAULT_LOCAL_HOST_ID;
/// Maximum ASCII byte length of a workspace preset slug (`<slug>.toml`).
pub const MAX_WORKSPACE_PRESET_SLUG_LEN: usize = 48;
/// Maximum Unicode scalar length of a workspace preset `label`.
pub const MAX_WORKSPACE_PRESET_LABEL_CHARS: usize = 128;
/// Maximum Unicode scalar length of a workspace preset session `title`.
pub const MAX_WORKSPACE_PRESET_TITLE_CHARS: usize = 128;
/// Maximum byte length of a workspace preset session `cwd`.
pub const MAX_WORKSPACE_PRESET_CWD_BYTES: usize = 1024;
/// Maximum byte size read from a single workspace preset TOML file (`64 KiB`).
pub const MAX_WORKSPACE_PRESET_FILE_BYTES: usize = 64 * 1024;
/// Maximum number of `[[sessions]]` entries permitted in a single workspace preset file.
pub const MAX_WORKSPACE_PRESET_SESSIONS: usize = 128;
/// Maximum number of `include` slugs permitted in a single workspace preset file.
pub const MAX_WORKSPACE_PRESET_INCLUDES: usize = 32;
/// Maximum recursive `include` nesting depth when expanding aggregate workspace presets.
pub const MAX_WORKSPACE_PRESET_INCLUDE_DEPTH: usize = 16;

#[cfg(target_os = "macos")]
const MACOS_O_NOFOLLOW: i32 = 0x0100;
#[cfg(target_os = "macos")]
const MACOS_O_NONBLOCK: i32 = 0x0004;

/// Typed errors returned while validating, loading, expanding, or saving workspace presets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspacePresetError {
    /// Slug violates `[a-z0-9][a-z0-9_-]*` or length bounds.
    InvalidSlug { slug: String, message: String },
    /// Requested preset file does not exist.
    NotFound { slug: String, path: PathBuf },
    /// An `include` entry references a preset slug that does not exist.
    MissingInclude {
        parent_slug: String,
        include_slug: String,
    },
    /// Aggregate `include` expansion encountered a cycle (e.g. `a -> b -> a`).
    IncludeCycle { chain: Vec<String> },
    /// Aggregate `include` nesting exceeded `MAX_WORKSPACE_PRESET_INCLUDE_DEPTH`.
    MaxIncludeDepthExceeded { slug: String, max_depth: usize },
    /// Directory or file path failed traversal or symlink safety checks.
    InvalidPath { path: PathBuf, message: String },
    /// TOML syntax or schema error while parsing a preset file.
    Parse {
        path: Option<PathBuf>,
        line: Option<usize>,
        message: String,
    },
    /// Field validation error in a preset or session entry.
    Validation { field: String, message: String },
    /// Filesystem I/O failure with human-readable context.
    Io { context: String, message: String },
}

impl fmt::Display for WorkspacePresetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSlug { slug, message } => {
                write!(f, "invalid workspace preset slug `{slug}`: {message}")
            }
            Self::NotFound { slug, path } => {
                write!(
                    f,
                    "workspace preset `{slug}` not found at {}",
                    path.display()
                )
            }
            Self::MissingInclude {
                parent_slug,
                include_slug,
            } => write!(
                f,
                "workspace preset `{parent_slug}` includes missing preset `{include_slug}`"
            ),
            Self::IncludeCycle { chain } => {
                write!(f, "workspace preset include cycle: {}", chain.join(" -> "))
            }
            Self::MaxIncludeDepthExceeded { slug, max_depth } => write!(
                f,
                "workspace preset `{slug}` exceeded maximum include depth of {max_depth}"
            ),
            Self::InvalidPath { path, message } => {
                write!(f, "unsafe workspace preset path {}: {message}", path.display())
            }
            Self::Parse {
                path,
                line,
                message,
            } => match (path, line) {
                (Some(path), Some(line)) => {
                    write!(f, "parse {}: line {line}: {message}", path.display())
                }
                (Some(path), None) => write!(f, "parse {}: {message}", path.display()),
                (None, Some(line)) => write!(f, "line {line}: {message}"),
                (None, None) => write!(f, "{message}"),
            },
            Self::Validation { field, message } => {
                write!(f, "invalid workspace preset field `{field}`: {message}")
            }
            Self::Io { context, message } => write!(f, "{context}: {message}"),
        }
    }
}

impl std::error::Error for WorkspacePresetError {}

impl From<WorkspacePresetError> for CoreError {
    fn from(err: WorkspacePresetError) -> Self {
        CoreError::InvalidConfig {
            key: "workspace_preset".into(),
            message: err.to_string(),
        }
    }
}

/// One declarative terminal session entry inside a workspace preset TOML file (`[[sessions]]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePresetSession {
    /// Optional Sidebar folder name grouping this Session.
    pub folder: Option<String>,
    /// Required Sidebar Session title.
    pub title: String,
    /// Target Host identifier (defaults to `"local"`).
    pub host: String,
    /// Optional initial working directory for the spawned Session.
    pub cwd: Option<String>,
    /// Optional `[agents.<id>]` profile identifier launched inside the Session.
    pub agent: Option<String>,
}

impl WorkspacePresetSession {
    /// Deduplication & idempotency identity `(folder, title, host)`.
    pub fn dedup_key(&self) -> (Option<&str>, &str, &str) {
        (self.folder.as_deref(), self.title.as_str(), self.host.as_str())
    }

    /// Serializes this session entry to JSON for MCP responses.
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "folder".into(),
            match &self.folder {
                Some(folder) => JsonValue::String(folder.clone()),
                None => JsonValue::Null,
            },
        );
        map.insert("title".into(), JsonValue::String(self.title.clone()));
        map.insert("host".into(), JsonValue::String(self.host.clone()));
        map.insert(
            "cwd".into(),
            match &self.cwd {
                Some(cwd) => JsonValue::String(cwd.clone()),
                None => JsonValue::Null,
            },
        );
        map.insert(
            "agent".into(),
            match &self.agent {
                Some(agent) => JsonValue::String(agent.clone()),
                None => JsonValue::Null,
            },
        );
        JsonValue::Object(map)
    }

    /// Validates every field of this session entry.
    pub fn validate(&self) -> Result<(), WorkspacePresetError> {
        if let Some(folder) = self.folder.as_deref() {
            validate_preset_folder_name(folder)?;
        }
        validate_preset_title(&self.title)?;
        validate_preset_host(&self.host)?;
        if let Some(cwd) = self.cwd.as_deref() {
            validate_preset_cwd(cwd)?;
        }
        if let Some(agent) = self.agent.as_deref() {
            validate_preset_agent(agent)?;
        }
        Ok(())
    }
}

/// Declarative workspace preset loaded from or saved to `~/.config/owo/workspaces/<slug>.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePreset {
    /// Validated filename stem (`[a-z0-9][a-z0-9_-]*`).
    pub slug: String,
    /// Schema version (must equal `WORKSPACE_PRESET_SCHEMA_VERSION`).
    pub schema_version: u32,
    /// Human-readable display label shown in Command Palette and MCP responses.
    pub label: String,
    /// Optional ordered list of other workspace preset slugs recursively included before local `sessions`.
    pub include: Vec<String>,
    /// Ordered local session definitions declared in this preset file.
    pub sessions: Vec<WorkspacePresetSession>,
}

impl WorkspacePreset {
    /// Serializes this workspace preset summary to JSON for `list_presets` / `save_preset` responses.
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("slug".into(), JsonValue::String(self.slug.clone()));
        map.insert(
            "schema_version".into(),
            JsonValue::Integer(i64::from(self.schema_version)),
        );
        map.insert("label".into(), JsonValue::String(self.label.clone()));
        map.insert(
            "include".into(),
            JsonValue::Array(
                self.include
                    .iter()
                    .map(|slug| JsonValue::String(slug.clone()))
                    .collect(),
            ),
        );
        map.insert(
            "sessions".into(),
            JsonValue::Array(self.sessions.iter().map(WorkspacePresetSession::to_json).collect()),
        );
        JsonValue::Object(map)
    }

    /// Re-validates every field of this preset fail-closed.
    pub fn validate(&self) -> Result<(), WorkspacePresetError> {
        validate_workspace_preset_slug(&self.slug)?;
        if self.schema_version != WORKSPACE_PRESET_SCHEMA_VERSION {
            return Err(WorkspacePresetError::Validation {
                field: "schema_version".into(),
                message: format!(
                    "unsupported schema_version {} (expected {WORKSPACE_PRESET_SCHEMA_VERSION})",
                    self.schema_version
                ),
            });
        }
        validate_preset_label(&self.label)?;
        if self.include.len() > MAX_WORKSPACE_PRESET_INCLUDES {
            return Err(WorkspacePresetError::Validation {
                field: "include".into(),
                message: format!(
                    "include list has {} entries (max {MAX_WORKSPACE_PRESET_INCLUDES})",
                    self.include.len()
                ),
            });
        }
        for included in &self.include {
            validate_workspace_preset_slug(included)?;
        }
        if self.sessions.len() > MAX_WORKSPACE_PRESET_SESSIONS {
            return Err(WorkspacePresetError::Validation {
                field: "sessions".into(),
                message: format!(
                    "preset has {} sessions (max {MAX_WORKSPACE_PRESET_SESSIONS})",
                    self.sessions.len()
                ),
            });
        }
        for session in &self.sessions {
            session.validate()?;
        }
        Ok(())
    }
}

/// Pure idempotent diff produced by `plan_preset_launch` so re-launching a preset never duplicates panes or folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePresetLaunchPlan {
    /// Sidebar folder names that do not yet exist and must be created before assigning sessions.
    pub folders_to_create: Vec<String>,
    /// Sessions that do not yet exist with the same `(folder, title, host)` and must be spawned.
    pub sessions_to_spawn: Vec<WorkspacePresetSession>,
    /// Number of resolved preset sessions skipped because an identical `(folder, title, host)` already exists.
    pub skipped_sessions: usize,
}

/// Resolves the canonical `~/.config/owo/workspaces` directory (honoring `$OWO_CONFIG_DIR` and `$XDG_CONFIG_HOME`).
pub fn default_workspace_presets_dir() -> Option<PathBuf> {
    default_owo_config_dir().map(|dir| dir.join(DEFAULT_WORKSPACE_PRESETS_RELATIVE_DIR))
}

/// Validates a workspace preset slug (`1..=48` ASCII `[a-z0-9_-]`, starting with `[a-z0-9]`).
pub fn validate_workspace_preset_slug(raw: &str) -> Result<String, WorkspacePresetError> {
    if raw.is_empty() || raw.len() > MAX_WORKSPACE_PRESET_SLUG_LEN {
        return Err(WorkspacePresetError::InvalidSlug {
            slug: raw.to_string(),
            message: format!(
                "must be 1..={MAX_WORKSPACE_PRESET_SLUG_LEN} ASCII lowercase [a-z0-9_-] characters"
            ),
        });
    }
    let bytes = raw.as_bytes();
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return Err(WorkspacePresetError::InvalidSlug {
            slug: raw.to_string(),
            message: "must start with an ASCII lowercase letter or digit [a-z0-9]".into(),
        });
    }
    if !bytes
        .iter()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
    {
        return Err(WorkspacePresetError::InvalidSlug {
            slug: raw.to_string(),
            message: "must contain only ASCII lowercase letters, digits, `-`, or `_`".into(),
        });
    }
    Ok(raw.to_string())
}

/// Parses a single workspace preset TOML document for `slug`.
pub fn parse_workspace_preset_toml(
    slug: &str,
    raw: &str,
) -> Result<WorkspacePreset, WorkspacePresetError> {
    let validated_slug = validate_workspace_preset_slug(slug)?;
    if raw.len() > MAX_WORKSPACE_PRESET_FILE_BYTES {
        return Err(WorkspacePresetError::Parse {
            path: None,
            line: None,
            message: format!(
                "workspace preset exceeds maximum size of {MAX_WORKSPACE_PRESET_FILE_BYTES} bytes"
            ),
        });
    }

    let mut schema_version: Option<u32> = None;
    let mut label: Option<String> = None;
    let mut include: Option<Vec<String>> = None;
    let mut sessions: Vec<WorkspacePresetSession> = Vec::new();
    let mut current_session: Option<PendingSession> = None;

    let lines: Vec<&str> = raw.lines().collect();
    let mut idx = 0usize;
    while idx < lines.len() {
        let line_number = idx + 1;
        let stripped = strip_toml_comment(lines[idx]).trim();
        if stripped.is_empty() {
            idx += 1;
            continue;
        }

        if stripped.starts_with("[[") && stripped.ends_with("]]") {
            let table_name = stripped[2..stripped.len() - 2].trim();
            if table_name != "sessions" {
                return Err(WorkspacePresetError::Parse {
                    path: None,
                    line: Some(line_number),
                    message: format!("unknown array-of-tables section `[[{table_name}]]`"),
                });
            }
            if let Some(pending) = current_session.take() {
                sessions.push(pending.finalize()?);
            }
            if sessions.len() >= MAX_WORKSPACE_PRESET_SESSIONS {
                return Err(WorkspacePresetError::Validation {
                    field: "sessions".into(),
                    message: format!(
                        "preset exceeds maximum of {MAX_WORKSPACE_PRESET_SESSIONS} sessions"
                    ),
                });
            }
            current_session = Some(PendingSession::new(line_number));
            idx += 1;
            continue;
        }

        if stripped.starts_with('[') {
            return Err(WorkspacePresetError::Parse {
                path: None,
                line: Some(line_number),
                message: format!("unsupported table header `{stripped}` (only `[[sessions]]` is allowed)"),
            });
        }

        let Some((key, raw_value)) = split_toml_key_value(stripped) else {
            return Err(WorkspacePresetError::Parse {
                path: None,
                line: Some(line_number),
                message: format!("expected `key = value`, found `{stripped}`"),
            });
        };

        let mut value_buf = raw_value.trim().to_string();
        if value_buf.starts_with('[') && !array_brackets_balanced(&value_buf) {
            while idx + 1 < lines.len() && !array_brackets_balanced(&value_buf) {
                idx += 1;
                let cont = strip_toml_comment(lines[idx]).trim();
                if !cont.is_empty() {
                    value_buf.push(' ');
                    value_buf.push_str(cont);
                }
            }
        }

        if let Some(pending) = current_session.as_mut() {
            pending.set_field(key, &value_buf, line_number)?;
        } else {
            match key {
                "schema_version" => {
                    if schema_version.is_some() {
                        return Err(WorkspacePresetError::Parse {
                            path: None,
                            line: Some(line_number),
                            message: "duplicate top-level key `schema_version`".into(),
                        });
                    }
                    let parsed = value_buf.parse::<u32>().map_err(|_| {
                        WorkspacePresetError::Parse {
                            path: None,
                            line: Some(line_number),
                            message: format!("expected integer for `schema_version`, found `{value_buf}`"),
                        }
                    })?;
                    schema_version = Some(parsed);
                }
                "label" => {
                    if label.is_some() {
                        return Err(WorkspacePresetError::Parse {
                            path: None,
                            line: Some(line_number),
                            message: "duplicate top-level key `label`".into(),
                        });
                    }
                    let parsed = parse_toml_string(&value_buf, "label", line_number)
                        .map_err(|err| WorkspacePresetError::Parse {
                            path: None,
                            line: Some(line_number),
                            message: err.to_string(),
                        })?;
                    label = Some(parsed.trim().to_string());
                }
                "include" => {
                    if include.is_some() {
                        return Err(WorkspacePresetError::Parse {
                            path: None,
                            line: Some(line_number),
                            message: "duplicate top-level key `include`".into(),
                        });
                    }
                    let parsed = parse_toml_string_array(&value_buf, "include", line_number)
                        .map_err(|err| WorkspacePresetError::Parse {
                            path: None,
                            line: Some(line_number),
                            message: err.to_string(),
                        })?;
                    include = Some(parsed);
                }
                other => {
                    return Err(WorkspacePresetError::Parse {
                        path: None,
                        line: Some(line_number),
                        message: format!("unknown top-level key `{other}`"),
                    });
                }
            }
        }

        idx += 1;
    }

    if let Some(pending) = current_session.take() {
        sessions.push(pending.finalize()?);
    }

    let preset = WorkspacePreset {
        slug: validated_slug.clone(),
        schema_version: schema_version.unwrap_or(WORKSPACE_PRESET_SCHEMA_VERSION),
        label: label.unwrap_or(validated_slug),
        include: include.unwrap_or_default(),
        sessions,
    };
    preset.validate()?;
    Ok(preset)
}

/// Serializes a validated `WorkspacePreset` into canonical TOML.
pub fn serialize_workspace_preset_toml(
    preset: &WorkspacePreset,
) -> Result<String, WorkspacePresetError> {
    preset.validate()?;
    let mut out = String::new();
    out.push_str(&format!("schema_version = {}\n", preset.schema_version));
    out.push_str(&format!("label = {}\n", format_toml_string(&preset.label)));
    if !preset.include.is_empty() {
        let items: Vec<String> = preset
            .include
            .iter()
            .map(|slug| format_toml_string(slug))
            .collect();
        out.push_str(&format!("include = [{}]\n", items.join(", ")));
    }
    for session in &preset.sessions {
        out.push('\n');
        out.push_str("[[sessions]]\n");
        if let Some(folder) = session.folder.as_deref() {
            out.push_str(&format!("folder = {}\n", format_toml_string(folder)));
        }
        out.push_str(&format!("title = {}\n", format_toml_string(&session.title)));
        out.push_str(&format!("host = {}\n", format_toml_string(&session.host)));
        if let Some(cwd) = session.cwd.as_deref() {
            out.push_str(&format!("cwd = {}\n", format_toml_string(cwd)));
        }
        if let Some(agent) = session.agent.as_deref() {
            out.push_str(&format!("agent = {}\n", format_toml_string(agent)));
        }
    }
    Ok(out)
}

/// Lists all valid workspace presets stored as `<slug>.toml` in `dir`, sorted by `slug`.
///
/// Returns an empty list if `dir` does not exist yet. Fails closed on `..` traversal, symlinks,
/// or malformed `.toml` files.
pub fn list_workspace_presets(dir: &Path) -> Result<Vec<WorkspacePreset>, WorkspacePresetError> {
    validate_preset_dir_path(dir)?;
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(WorkspacePresetError::Io {
                context: format!("read {}", dir.display()),
                message: err.to_string(),
            });
        }
    };

    let mut slugs = Vec::new();
    for entry_res in entries {
        let entry = entry_res.map_err(|err| WorkspacePresetError::Io {
            context: format!("read entry in {}", dir.display()),
            message: err.to_string(),
        })?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        // Skip hidden dotfiles (for example `.DS_Store` or atomic temp files).
        if name.starts_with('.') {
            continue;
        }
        let Some(stem) = name.strip_suffix(".toml") else {
            continue;
        };
        let slug = validate_workspace_preset_slug(stem)?;
        slugs.push(slug);
    }
    slugs.sort();

    let mut presets = Vec::with_capacity(slugs.len());
    for slug in slugs {
        presets.push(load_workspace_preset(dir, &slug)?);
    }
    Ok(presets)
}

/// Loads and validates `<dir>/<slug>.toml`, rejecting traversal, symlinks, and oversized files.
pub fn load_workspace_preset(
    dir: &Path,
    slug: &str,
) -> Result<WorkspacePreset, WorkspacePresetError> {
    validate_preset_dir_path(dir)?;
    let validated_slug = validate_workspace_preset_slug(slug)?;
    let path = dir.join(format!("{validated_slug}.toml"));
    let raw = read_preset_file_checked(&path, &validated_slug)?;
    parse_workspace_preset_toml(&validated_slug, &raw).map_err(|err| match err {
        WorkspacePresetError::Parse {
            path: None,
            line,
            message,
        } => WorkspacePresetError::Parse {
            path: Some(path),
            line,
            message,
        },
        other => other,
    })
}

/// Recursively resolves `slug` (expanding `include` in order, followed by local `[[sessions]]`),
/// enforcing cycle detection, missing-include errors, and `(folder, title, host)` deduplication.
pub fn resolve_workspace_preset_sessions(
    dir: &Path,
    slug: &str,
) -> Result<Vec<WorkspacePresetSession>, WorkspacePresetError> {
    validate_preset_dir_path(dir)?;
    resolve_workspace_preset_sessions_with(slug, |candidate| load_workspace_preset(dir, candidate))
}

/// Recursively resolves `slug` from an in-memory map of presets using the same cycle detection,
/// missing-include validation, and `(folder, title, host)` deduplication as `resolve_workspace_preset_sessions`.
pub fn resolve_workspace_preset_sessions_in_memory(
    presets: &BTreeMap<String, WorkspacePreset>,
    slug: &str,
) -> Result<Vec<WorkspacePresetSession>, WorkspacePresetError> {
    resolve_workspace_preset_sessions_with(slug, |candidate| {
        presets
            .get(candidate)
            .cloned()
            .ok_or_else(|| WorkspacePresetError::NotFound {
                slug: candidate.to_string(),
                path: PathBuf::from(format!("{candidate}.toml")),
            })
    })
}

fn resolve_workspace_preset_sessions_with<F>(
    slug: &str,
    mut load: F,
) -> Result<Vec<WorkspacePresetSession>, WorkspacePresetError>
where
    F: FnMut(&str) -> Result<WorkspacePreset, WorkspacePresetError>,
{
    let root_slug = validate_workspace_preset_slug(slug)?;
    let mut stack = Vec::new();
    let mut seen: HashSet<(Option<String>, String, String)> = HashSet::new();
    let mut resolved = Vec::new();
    resolve_preset_recursive(&mut load, &root_slug, None, &mut stack, &mut seen, &mut resolved)?;
    Ok(resolved)
}

fn resolve_preset_recursive<F>(
    load: &mut F,
    slug: &str,
    parent_slug: Option<&str>,
    stack: &mut Vec<String>,
    seen: &mut HashSet<(Option<String>, String, String)>,
    out: &mut Vec<WorkspacePresetSession>,
) -> Result<(), WorkspacePresetError>
where
    F: FnMut(&str) -> Result<WorkspacePreset, WorkspacePresetError>,
{
    if let Some(cycle_start) = stack.iter().position(|entry| entry == slug) {
        let mut chain = stack[cycle_start..].to_vec();
        chain.push(slug.to_string());
        return Err(WorkspacePresetError::IncludeCycle { chain });
    }
    if stack.len() >= MAX_WORKSPACE_PRESET_INCLUDE_DEPTH {
        return Err(WorkspacePresetError::MaxIncludeDepthExceeded {
            slug: slug.to_string(),
            max_depth: MAX_WORKSPACE_PRESET_INCLUDE_DEPTH,
        });
    }

    let preset = match load(slug) {
        Ok(preset) => preset,
        Err(WorkspacePresetError::NotFound { path, .. }) => {
            if let Some(parent) = parent_slug {
                return Err(WorkspacePresetError::MissingInclude {
                    parent_slug: parent.to_string(),
                    include_slug: slug.to_string(),
                });
            }
            return Err(WorkspacePresetError::NotFound {
                slug: slug.to_string(),
                path,
            });
        }
        Err(err) => return Err(err),
    };

    stack.push(preset.slug.clone());
    for included in &preset.include {
        resolve_preset_recursive(load, included, Some(&preset.slug), stack, seen, out)?;
    }
    for session in preset.sessions {
        let key = (
            session.folder.clone(),
            session.title.clone(),
            session.host.clone(),
        );
        if seen.insert(key) {
            out.push(session);
        }
    }
    stack.pop();
    Ok(())
}

/// Atomically writes `preset` to `<dir>/<slug>.toml` with `0700` directory and `0600` file permissions.
pub fn save_workspace_preset(
    dir: &Path,
    slug: &str,
    preset: &WorkspacePreset,
) -> Result<PathBuf, WorkspacePresetError> {
    validate_preset_dir_path(dir)?;
    let validated_slug = validate_workspace_preset_slug(slug)?;
    let mut normalized = preset.clone();
    normalized.slug = validated_slug.clone();
    let payload = serialize_workspace_preset_toml(&normalized)?;

    ensure_private_directory_strict(dir).map_err(|(context, err)| WorkspacePresetError::Io {
        context,
        message: err.to_string(),
    })?;
    let path = dir.join(format!("{validated_slug}.toml"));
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
            return Err(WorkspacePresetError::InvalidPath {
                path,
                message: "refusing to overwrite symlink or non-regular file".into(),
            });
        }
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(WorkspacePresetError::Io {
                context: format!("stat {}", path.display()),
                message: err.to_string(),
            });
        }
    }

    write_text_file_atomic(&path, &payload).map_err(|(context, err)| WorkspacePresetError::Io {
        context,
        message: err.to_string(),
    })?;
    Ok(path)
}

/// Safely deletes `<dir>/<slug>.toml`, rejecting traversal, invalid slugs, symlinks, and non-regular files.
pub fn delete_workspace_preset(dir: &Path, slug: &str) -> Result<PathBuf, WorkspacePresetError> {
    validate_preset_dir_path(dir)?;
    let validated_slug = validate_workspace_preset_slug(slug)?;
    let path = dir.join(format!("{validated_slug}.toml"));
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
            return Err(WorkspacePresetError::InvalidPath {
                path,
                message: "refusing to delete symlink or non-regular file".into(),
            });
        }
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(WorkspacePresetError::NotFound {
                slug: validated_slug,
                path,
            });
        }
        Err(err) => {
            return Err(WorkspacePresetError::Io {
                context: format!("stat {}", path.display()),
                message: err.to_string(),
            });
        }
    }

    fs::remove_file(&path).map_err(|err| WorkspacePresetError::Io {
        context: format!("remove {}", path.display()),
        message: err.to_string(),
    })?;
    Ok(path)
}

/// Computes the idempotent launch plan for `resolved_sessions` against currently open `existing_folders` and `existing_sessions`.
pub fn plan_preset_launch(
    existing_folders: &[SessionFolder],
    existing_sessions: &[Session],
    resolved_sessions: &[WorkspacePresetSession],
) -> WorkspacePresetLaunchPlan {
    let folder_name_by_id: HashMap<&str, &str> = existing_folders
        .iter()
        .map(|folder| (folder.id.as_str(), folder.name.as_str()))
        .collect();
    let mut known_folders: HashSet<&str> = existing_folders
        .iter()
        .map(|folder| folder.name.as_str())
        .collect();
    let mut existing_keys: HashSet<(Option<String>, String, String)> = existing_sessions
        .iter()
        .filter(|session| !session.is_helper && !session.is_webview() && !session.is_external_app())
        .map(|session| {
            let folder_name = session
                .folder_id
                .as_deref()
                .and_then(|id| folder_name_by_id.get(id).copied())
                .map(str::to_string);
            (
                folder_name,
                session.title.clone(),
                session.host_id.as_str().to_string(),
            )
        })
        .collect();

    let mut folders_to_create = Vec::new();
    let mut sessions_to_spawn = Vec::new();
    let mut skipped_sessions = 0usize;

    for session in resolved_sessions {
        if let Some(folder_name) = session.folder.as_deref()
            && known_folders.insert(folder_name)
        {
            folders_to_create.push(folder_name.to_string());
        }
        let key = (
            session.folder.clone(),
            session.title.clone(),
            session.host.clone(),
        );
        if existing_keys.insert(key) {
            sessions_to_spawn.push(session.clone());
        } else {
            skipped_sessions = skipped_sessions.saturating_add(1);
        }
    }

    WorkspacePresetLaunchPlan {
        folders_to_create,
        sessions_to_spawn,
        skipped_sessions,
    }
}

/// Snapshots currently open non-helper, non-webview, non-external-app Sessions and their Sidebar folders into a `WorkspacePreset`.
pub fn snapshot_workspace_preset(
    slug: &str,
    label: &str,
    existing_folders: &[SessionFolder],
    existing_sessions: &[Session],
) -> Result<WorkspacePreset, WorkspacePresetError> {
    let validated_slug = validate_workspace_preset_slug(slug)?;
    let trimmed_label = label.trim();
    let resolved_label = if trimmed_label.is_empty() {
        validated_slug.clone()
    } else {
        trimmed_label.to_string()
    };
    validate_preset_label(&resolved_label)?;

    let folder_name_by_id: HashMap<&str, &str> = existing_folders
        .iter()
        .map(|folder| (folder.id.as_str(), folder.name.as_str()))
        .collect();
    let mut seen: HashSet<(Option<String>, String, String)> = HashSet::new();
    let mut sessions = Vec::new();

    for session in existing_sessions {
        if session.is_helper || session.is_webview() || session.is_external_app() {
            continue;
        }
        let folder = session
            .folder_id
            .as_deref()
            .and_then(|id| folder_name_by_id.get(id).copied())
            .map(str::to_string);
        let title = session.title.trim().to_string();
        if title.is_empty() {
            continue;
        }
        let host = session.host_id.as_str().to_string();
        let key = (folder.clone(), title.clone(), host.clone());
        if !seen.insert(key) {
            continue;
        }
        let cwd = session
            .working_directory
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty() && !dir.chars().any(char::is_control))
            .map(str::to_string);
        let agent = session
            .agent_profile
            .as_deref()
            .map(str::trim)
            .filter(|id| is_valid_agent_id(id))
            .map(str::to_string);
        sessions.push(WorkspacePresetSession {
            folder,
            title,
            host,
            cwd,
            agent,
        });
    }

    let preset = WorkspacePreset {
        slug: validated_slug,
        schema_version: WORKSPACE_PRESET_SCHEMA_VERSION,
        label: resolved_label,
        include: Vec::new(),
        sessions,
    };
    preset.validate()?;
    Ok(preset)
}

#[derive(Debug)]
struct PendingSession {
    header_line: usize,
    folder: Option<String>,
    title: Option<String>,
    host: Option<String>,
    cwd: Option<String>,
    agent: Option<String>,
}

impl PendingSession {
    fn new(header_line: usize) -> Self {
        Self {
            header_line,
            folder: None,
            title: None,
            host: None,
            cwd: None,
            agent: None,
        }
    }

    fn set_field(
        &mut self,
        key: &str,
        raw_value: &str,
        line_number: usize,
    ) -> Result<(), WorkspacePresetError> {
        let parsed =
            parse_toml_string(raw_value, key, line_number).map_err(|err| {
                WorkspacePresetError::Parse {
                    path: None,
                    line: Some(line_number),
                    message: err.to_string(),
                }
            })?;
        let target = match key {
            "folder" => &mut self.folder,
            "title" => &mut self.title,
            "host" => &mut self.host,
            "cwd" => &mut self.cwd,
            "agent" => &mut self.agent,
            other => {
                return Err(WorkspacePresetError::Parse {
                    path: None,
                    line: Some(line_number),
                    message: format!("unknown key `{other}` in `[[sessions]]`"),
                });
            }
        };
        if target.is_some() {
            return Err(WorkspacePresetError::Parse {
                path: None,
                line: Some(line_number),
                message: format!("duplicate key `{key}` in `[[sessions]]`"),
            });
        }
        *target = Some(parsed.trim().to_string());
        Ok(())
    }

    fn finalize(self) -> Result<WorkspacePresetSession, WorkspacePresetError> {
        let Some(title) = self.title else {
            return Err(WorkspacePresetError::Parse {
                path: None,
                line: Some(self.header_line),
                message: "missing required `title` in `[[sessions]]`".into(),
            });
        };
        let session = WorkspacePresetSession {
            folder: self.folder,
            title,
            host: self
                .host
                .unwrap_or_else(|| DEFAULT_WORKSPACE_PRESET_HOST.to_string()),
            cwd: self.cwd,
            agent: self.agent,
        };
        session.validate()?;
        Ok(session)
    }
}

fn validate_preset_dir_path(dir: &Path) -> Result<(), WorkspacePresetError> {
    if dir
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(WorkspacePresetError::InvalidPath {
            path: dir.to_path_buf(),
            message: "directory path must not contain `..` traversal".into(),
        });
    }
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(WorkspacePresetError::InvalidPath {
                    path: dir.to_path_buf(),
                    message: "workspaces directory must not be a symlink".into(),
                });
            }
            if !meta.file_type().is_dir() {
                return Err(WorkspacePresetError::InvalidPath {
                    path: dir.to_path_buf(),
                    message: "workspaces path exists but is not a directory".into(),
                });
            }
            Ok(())
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(WorkspacePresetError::Io {
            context: format!("stat {}", dir.display()),
            message: err.to_string(),
        }),
    }
}

fn read_preset_file_checked(path: &Path, slug: &str) -> Result<String, WorkspacePresetError> {
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(WorkspacePresetError::InvalidPath {
            path: path.to_path_buf(),
            message: "preset path must not contain `..` traversal".into(),
        });
    }
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(WorkspacePresetError::NotFound {
                slug: slug.to_string(),
                path: path.to_path_buf(),
            });
        }
        Err(err) => {
            return Err(WorkspacePresetError::Io {
                context: format!("stat {}", path.display()),
                message: err.to_string(),
            });
        }
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(WorkspacePresetError::InvalidPath {
            path: path.to_path_buf(),
            message: "refusing to read symlink or non-regular preset file".into(),
        });
    }

    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "macos")]
    {
        options.custom_flags(MACOS_O_NOFOLLOW | MACOS_O_NONBLOCK);
    }
    let file = options.open(path).map_err(|err| {
        if err.kind() == ErrorKind::NotFound {
            WorkspacePresetError::NotFound {
                slug: slug.to_string(),
                path: path.to_path_buf(),
            }
        } else {
            WorkspacePresetError::Io {
                context: format!("open {}", path.display()),
                message: err.to_string(),
            }
        }
    })?;

    let mut bytes = Vec::new();
    file.take((MAX_WORKSPACE_PRESET_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|err| WorkspacePresetError::Io {
            context: format!("read {}", path.display()),
            message: err.to_string(),
        })?;
    if bytes.len() > MAX_WORKSPACE_PRESET_FILE_BYTES {
        return Err(WorkspacePresetError::Parse {
            path: Some(path.to_path_buf()),
            line: None,
            message: format!(
                "workspace preset exceeds maximum size of {MAX_WORKSPACE_PRESET_FILE_BYTES} bytes"
            ),
        });
    }
    String::from_utf8(bytes).map_err(|err| WorkspacePresetError::Parse {
        path: Some(path.to_path_buf()),
        line: None,
        message: format!("preset file is not valid UTF-8: {err}"),
    })
}

fn validate_preset_label(label: &str) -> Result<(), WorkspacePresetError> {
    if label.trim().is_empty() {
        return Err(WorkspacePresetError::Validation {
            field: "label".into(),
            message: "label must not be empty".into(),
        });
    }
    if label.chars().count() > MAX_WORKSPACE_PRESET_LABEL_CHARS {
        return Err(WorkspacePresetError::Validation {
            field: "label".into(),
            message: format!("label exceeds {MAX_WORKSPACE_PRESET_LABEL_CHARS} characters"),
        });
    }
    if label.chars().any(char::is_control) {
        return Err(WorkspacePresetError::Validation {
            field: "label".into(),
            message: "label must not contain control characters".into(),
        });
    }
    Ok(())
}

fn validate_preset_folder_name(folder: &str) -> Result<(), WorkspacePresetError> {
    if folder.trim().is_empty() {
        return Err(WorkspacePresetError::Validation {
            field: "sessions.folder".into(),
            message: "folder name must not be empty".into(),
        });
    }
    if folder.chars().count() > MAX_FOLDER_NAME_CHARS {
        return Err(WorkspacePresetError::Validation {
            field: "sessions.folder".into(),
            message: format!("folder name exceeds {MAX_FOLDER_NAME_CHARS} characters"),
        });
    }
    if folder.chars().any(char::is_control) {
        return Err(WorkspacePresetError::Validation {
            field: "sessions.folder".into(),
            message: "folder name must not contain control characters".into(),
        });
    }
    Ok(())
}

fn validate_preset_title(title: &str) -> Result<(), WorkspacePresetError> {
    if title.trim().is_empty() {
        return Err(WorkspacePresetError::Validation {
            field: "sessions.title".into(),
            message: "session title must not be empty".into(),
        });
    }
    if title.chars().count() > MAX_WORKSPACE_PRESET_TITLE_CHARS {
        return Err(WorkspacePresetError::Validation {
            field: "sessions.title".into(),
            message: format!("session title exceeds {MAX_WORKSPACE_PRESET_TITLE_CHARS} characters"),
        });
    }
    if title.chars().any(char::is_control) {
        return Err(WorkspacePresetError::Validation {
            field: "sessions.title".into(),
            message: "session title must not contain control characters".into(),
        });
    }
    Ok(())
}

fn validate_preset_host(host: &str) -> Result<(), WorkspacePresetError> {
    if host.is_empty() || host.len() > 64 {
        return Err(WorkspacePresetError::Validation {
            field: "sessions.host".into(),
            message: "host id must be 1..=64 ASCII [a-zA-Z0-9._-] characters".into(),
        });
    }
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(WorkspacePresetError::Validation {
            field: "sessions.host".into(),
            message: format!("invalid host id `{host}`"),
        });
    }
    Ok(())
}

fn validate_preset_cwd(cwd: &str) -> Result<(), WorkspacePresetError> {
    if cwd.trim().is_empty() {
        return Err(WorkspacePresetError::Validation {
            field: "sessions.cwd".into(),
            message: "cwd must not be empty".into(),
        });
    }
    if cwd.len() > MAX_WORKSPACE_PRESET_CWD_BYTES {
        return Err(WorkspacePresetError::Validation {
            field: "sessions.cwd".into(),
            message: format!("cwd exceeds {MAX_WORKSPACE_PRESET_CWD_BYTES} bytes"),
        });
    }
    if cwd.chars().any(char::is_control) {
        return Err(WorkspacePresetError::Validation {
            field: "sessions.cwd".into(),
            message: "cwd must not contain control characters".into(),
        });
    }
    Ok(())
}

fn validate_preset_agent(agent: &str) -> Result<(), WorkspacePresetError> {
    if !is_valid_agent_id(agent) {
        return Err(WorkspacePresetError::Validation {
            field: "sessions.agent".into(),
            message: format!("invalid agent profile id `{agent}`"),
        });
    }
    Ok(())
}

fn format_toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
