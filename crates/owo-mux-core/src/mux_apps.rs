use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
#[cfg(target_os = "macos")]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use crate::domain::{
    ExternalAppTarget, MAX_FOLDER_NAME_CHARS, Session, SessionId, validate_external_app_bundle_id,
    validate_external_app_name,
};
use crate::error::CoreError;
use crate::host_config::OwoMuxConfig;
use crate::json::JsonValue;
use crate::tickets::{
    array_brackets_balanced, parse_toml_key, parse_toml_string, parse_toml_string_array,
    split_toml_key_value, strip_toml_comment,
};

/// Maximum ASCII byte length of a `[mux.apps.<id>]` identifier slug.
pub const MAX_MUX_APP_ID_LEN: usize = 48;
/// Maximum Unicode scalar length of a configured app display `title`.
pub const MAX_MUX_APP_TITLE_CHARS: usize = 128;
/// Maximum byte length of a configured app `command` path.
pub const MAX_MUX_APP_COMMAND_BYTES: usize = 1024;
/// Maximum number of argv entries permitted in `[mux.apps.<id>].args`.
pub const MAX_MUX_APP_ARGS: usize = 64;
/// Maximum byte length of a single argv entry in `[mux.apps.<id>].args`.
pub const MAX_MUX_APP_ARG_BYTES: usize = 4096;
/// Maximum byte size read from `mux.toml` when loading `[mux.apps.*]` (`64 KiB`).
pub const MAX_MUX_APPS_CONFIG_BYTES: usize = 64 * 1024;

#[cfg(target_os = "macos")]
const MACOS_O_NOFOLLOW: i32 = 0x0100;
#[cfg(target_os = "macos")]
const MACOS_O_NONBLOCK: i32 = 0x0004;

/// POSIX/Unix shell executable basenames forbidden from invoking `-c` / `--command` snippets.
const DISALLOWED_SHELL_BASENAMES: [&str; 9] = [
    "sh", "bash", "zsh", "dash", "fish", "ksh", "csh", "tcsh", "ash",
];

/// Declarative local external desktop app launcher parsed from `[mux.apps.<id>]` in `~/.config/owo/mux.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfiguredMuxApp {
    /// Validated lowercase table slug (`1..=48` ASCII `[a-z0-9_-]`, starting with `[a-z0-9]`).
    pub id: String,
    /// Required human-readable display name shown in Sidebar and Command Palette.
    pub title: String,
    /// Required explicit absolute (`/…`) or home-relative (`~/…`) executable or `.app` bundle path.
    pub command: String,
    /// Optional explicit argv vector passed directly without shell interpretation.
    pub args: Vec<String>,
    /// Optional macOS bundle identifier (`com.example.tool`) for focus/dock identity.
    pub bundle_id: Option<String>,
    /// Optional desktop application display name for focus/dock identity.
    pub app_name: Option<String>,
    /// Optional Sidebar folder grouping name applied when registering the External App Session.
    pub folder: Option<String>,
    /// Whether the launched app participates in center-stage docking (defaults to `true`).
    pub dock: bool,
}

impl ConfiguredMuxApp {
    /// Serializes this launcher entry to JSON for `list_configured_apps` responses.
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("id".into(), JsonValue::String(self.id.clone()));
        map.insert("title".into(), JsonValue::String(self.title.clone()));
        map.insert("command".into(), JsonValue::String(self.command.clone()));
        map.insert(
            "args".into(),
            JsonValue::Array(
                self.args
                    .iter()
                    .map(|arg| JsonValue::String(arg.clone()))
                    .collect(),
            ),
        );
        map.insert(
            "bundle_id".into(),
            match &self.bundle_id {
                Some(value) => JsonValue::String(value.clone()),
                None => JsonValue::Null,
            },
        );
        map.insert(
            "app_name".into(),
            match &self.app_name {
                Some(value) => JsonValue::String(value.clone()),
                None => JsonValue::Null,
            },
        );
        map.insert(
            "folder".into(),
            match &self.folder {
                Some(value) => JsonValue::String(value.clone()),
                None => JsonValue::Null,
            },
        );
        map.insert("dock".into(), JsonValue::Bool(self.dock));
        JsonValue::Object(map)
    }

    /// Builds a validated `ExternalAppTarget` for registering this app as an External App Session.
    ///
    /// Falls back to a validated bundle stem, `title`, or `id` for `app_name` when neither
    /// `bundle_id`, `app_name`, nor `pid` is present so `.app` launches stay focusable.
    pub fn to_external_app_target(&self, pid: Option<u32>) -> Result<ExternalAppTarget, CoreError> {
        let fallback_app_name =
            if self.bundle_id.is_none() && self.app_name.is_none() && pid.is_none() {
                derive_fallback_app_name(self)
            } else {
                None
            };
        let app_name = self.app_name.clone().or(fallback_app_name);
        ExternalAppTarget::new(self.bundle_id.clone(), app_name, pid, None)
    }

    /// Re-validates every field of this `ConfiguredMuxApp` fail-closed.
    pub fn validate(&self) -> Result<(), CoreError> {
        validate_mux_app_id(&self.id)?;
        validate_mux_app_title(&self.title, &format!("mux.apps.{}.title", self.id))?;
        validate_mux_app_command(&self.command, &format!("mux.apps.{}.command", self.id))?;
        validate_mux_app_args(&self.args, &format!("mux.apps.{}.args", self.id))?;
        reject_shell_dash_c_invocation(
            &self.command,
            &self.args,
            &format!("mux.apps.{}.command", self.id),
        )?;
        if let Some(bundle_id) = self.bundle_id.as_deref() {
            validate_external_app_bundle_id(bundle_id)?;
        }
        if let Some(app_name) = self.app_name.as_deref() {
            validate_external_app_name(app_name)?;
        }
        if let Some(folder) = self.folder.as_deref() {
            validate_mux_app_folder(folder, &format!("mux.apps.{}.folder", self.id))?;
        }
        Ok(())
    }
}

/// Resolves the canonical `~/.config/owo/mux.toml` path (honoring `$OWO_CONFIG_DIR` and `$XDG_CONFIG_HOME`).
pub fn default_mux_apps_config_path() -> Option<PathBuf> {
    OwoMuxConfig::default_path()
}

/// Validates a `[mux.apps.<id>]` identifier (`1..=48` ASCII `[a-z0-9_-]`, starting with `[a-z0-9]`).
pub fn validate_mux_app_id(raw: &str) -> Result<String, CoreError> {
    if raw.is_empty() || raw.len() > MAX_MUX_APP_ID_LEN {
        return Err(CoreError::InvalidConfig {
            key: "mux.apps.id".into(),
            message: format!(
                "app id `{raw}` must be 1..={MAX_MUX_APP_ID_LEN} ASCII lowercase [a-z0-9_-] characters"
            ),
        });
    }
    let bytes = raw.as_bytes();
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return Err(CoreError::InvalidConfig {
            key: "mux.apps.id".into(),
            message: format!(
                "app id `{raw}` must start with an ASCII lowercase letter or digit [a-z0-9]"
            ),
        });
    }
    if !bytes
        .iter()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
    {
        return Err(CoreError::InvalidConfig {
            key: "mux.apps.id".into(),
            message: format!(
                "app id `{raw}` contains invalid characters (expected ASCII lowercase [a-z0-9_-])"
            ),
        });
    }
    Ok(raw.to_string())
}

/// Returns `true` when `path` targets a macOS `.app` application bundle (case-insensitive).
pub fn is_app_bundle_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
}

/// Resolves a validated `ConfiguredMuxApp` into an explicit argv `(program, args)` launch tuple with zero shell invocation.
///
/// Expands a leading `~/` safely against `home_dir`. Targets ending in `.app` launch via
/// `/usr/bin/open -a <expanded_path>` (appending `--args` only when `app.args` is non-empty);
/// direct binaries launch directly with `app.args`.
pub fn resolve_launch_invocation(
    app: &ConfiguredMuxApp,
    home_dir: Option<&Path>,
) -> Result<(PathBuf, Vec<String>), CoreError> {
    app.validate()?;
    let expanded = expand_command_path(
        &app.command,
        home_dir,
        &format!("mux.apps.{}.command", app.id),
    )?;
    if is_app_bundle_path(&expanded) {
        let expanded_str = expanded.to_str().ok_or_else(|| CoreError::InvalidConfig {
            key: format!("mux.apps.{}.command", app.id),
            message: "expanded app bundle path must be valid UTF-8".into(),
        })?;
        let mut open_args = Vec::with_capacity(app.args.len().saturating_add(3));
        open_args.push("-a".to_string());
        open_args.push(expanded_str.to_string());
        if !app.args.is_empty() {
            open_args.push("--args".to_string());
            open_args.extend(app.args.iter().cloned());
        }
        return Ok((PathBuf::from("/usr/bin/open"), open_args));
    }
    Ok((expanded, app.args.clone()))
}

/// Finds an existing primary (`window_key: None`) External App Session matching `app` by `bundle_id`, `app_name`, `title`, or derived `.app` bundle name.
pub fn find_matching_session_for_configured_app(
    sessions: &[Session],
    app: &ConfiguredMuxApp,
) -> Option<SessionId> {
    if let Some(bundle_id) = app.bundle_id.as_deref()
        && let Some(session) = sessions.iter().find(|session| {
            session.external_app.as_ref().is_some_and(|ext| {
                ext.window_key.is_none()
                    && ext
                        .bundle_id
                        .as_deref()
                        .is_some_and(|existing| existing.eq_ignore_ascii_case(bundle_id))
            })
        })
    {
        return Some(session.id);
    }

    if let Some(app_name) = app.app_name.as_deref()
        && let Some(session) = sessions.iter().find(|session| {
            session.external_app.as_ref().is_some_and(|ext| {
                ext.window_key.is_none()
                    && ext
                        .app_name
                        .as_deref()
                        .is_some_and(|existing| existing.eq_ignore_ascii_case(app_name))
            })
        })
    {
        return Some(session.id);
    }

    if let Some(session) = sessions.iter().find(|session| {
        session
            .external_app
            .as_ref()
            .is_some_and(|ext| ext.window_key.is_none())
            && session.title.eq_ignore_ascii_case(&app.title)
    }) {
        return Some(session.id);
    }

    if app.bundle_id.is_none()
        && app.app_name.is_none()
        && let Some(derived) = derive_fallback_app_name(app)
        && let Some(session) = sessions.iter().find(|session| {
            session.external_app.as_ref().is_some_and(|ext| {
                ext.window_key.is_none()
                    && ext
                        .app_name
                        .as_deref()
                        .is_some_and(|existing| existing.eq_ignore_ascii_case(&derived))
            })
        })
    {
        return Some(session.id);
    }

    None
}

/// Loads and validates `[mux.apps.<id>]` entries from `default_mux_apps_config_path()`, returning an empty list if absent.
pub fn load_default_configured_mux_apps() -> Result<Vec<ConfiguredMuxApp>, CoreError> {
    let Some(path) = default_mux_apps_config_path() else {
        return Ok(Vec::new());
    };
    load_configured_mux_apps_from_path(&path)
}

/// Loads and validates `[mux.apps.<id>]` entries from `path`, returning an empty list when `path` does not exist.
///
/// Rejects symlinks, non-regular files, world-writable files on Unix (`0o002`), traversal paths,
/// and oversized config files (`> 64 KiB`) fail-closed before parsing.
pub fn load_configured_mux_apps_from_path(path: &Path) -> Result<Vec<ConfiguredMuxApp>, CoreError> {
    let Some(content) = read_safe_mux_apps_file(path)? else {
        return Ok(Vec::new());
    };
    parse_mux_apps_toml(&content)
}

/// Parses and strictly validates all `[mux.apps.<id>]` tables from `toml_source`, sorted deterministically by `title` then `id`.
///
/// Unrelated tables (`[local]`, `[hosts.*]`, `[agents.*]`, `[mcp]`, `[tickets]`, `[theme]`, etc.)
/// are skipped cleanly. Malformed headers, duplicate sections/keys, unknown keys, missing required
/// fields, invalid paths, control bytes, or shell `-c` invocations fail closed with line numbers.
pub fn parse_mux_apps_toml(toml_source: &str) -> Result<Vec<ConfiguredMuxApp>, CoreError> {
    let mut drafts: BTreeMap<String, MuxAppDraft> = BTreeMap::new();
    let mut active_app_id: Option<String> = None;
    let lines: Vec<&str> = toml_source.lines().collect();
    let mut line_index: usize = 0;

    while line_index < lines.len() {
        let line_number = line_index + 1;
        let stripped = strip_toml_comment(lines[line_index]).trim();
        if stripped.is_empty() {
            line_index += 1;
            continue;
        }

        if let Some(after_open) = stripped.strip_prefix('[') {
            if active_app_id.is_none() && stripped.ends_with(',') {
                line_index += 1;
                continue;
            }
            if let Some(after_double) = after_open.strip_prefix('[') {
                let Some(array_inner) = after_double.strip_suffix("]]") else {
                    return Err(CoreError::InvalidConfig {
                        key: format!("line {line_number}"),
                        message: format!("unclosed array table header at line {line_number}"),
                    });
                };
                let trimmed = array_inner.trim();
                if is_mux_apps_table_prefix(trimmed) {
                    return Err(CoreError::InvalidConfig {
                        key: format!("line {line_number}"),
                        message: format!(
                            "`[[{trimmed}]]` is not valid; use `[mux.apps.<id>]` table syntax at line {line_number}"
                        ),
                    });
                }
                active_app_id = None;
                line_index += 1;
                continue;
            }

            let Some(section_name) = after_open.strip_suffix(']') else {
                return Err(CoreError::InvalidConfig {
                    key: format!("line {line_number}"),
                    message: format!("unclosed table header at line {line_number}"),
                });
            };
            let trimmed_section = section_name.trim();
            if trimmed_section.is_empty() {
                return Err(CoreError::InvalidConfig {
                    key: format!("line {line_number}"),
                    message: format!("empty table header at line {line_number}"),
                });
            }

            if let Some(parsed_id) = parse_mux_apps_section_header(trimmed_section, line_number)? {
                if drafts.contains_key(&parsed_id) {
                    return Err(CoreError::InvalidConfig {
                        key: format!("mux.apps.{parsed_id}"),
                        message: format!(
                            "duplicate `[mux.apps.{parsed_id}]` section at line {line_number}"
                        ),
                    });
                }
                drafts.insert(parsed_id.clone(), MuxAppDraft::new(line_number));
                active_app_id = Some(parsed_id);
            } else {
                active_app_id = None;
            }
            line_index += 1;
            continue;
        }

        let Some(ref app_id) = active_app_id else {
            line_index += 1;
            continue;
        };

        let Some((raw_key, raw_value_first_line)) = split_toml_key_value(stripped) else {
            return Err(CoreError::InvalidConfig {
                key: format!("mux.apps.{app_id}"),
                message: format!("expected `key = value` entry at line {line_number}"),
            });
        };

        let key = parse_toml_key(raw_key, line_number)?;
        let mut combined_value = raw_value_first_line.trim().to_string();

        if combined_value.starts_with('[') && !array_brackets_balanced(&combined_value) {
            while !array_brackets_balanced(&combined_value) {
                line_index += 1;
                if line_index >= lines.len() {
                    return Err(CoreError::InvalidConfig {
                        key: format!("mux.apps.{app_id}.{key}"),
                        message: format!("unterminated array starting at line {line_number}"),
                    });
                }
                let continuation = strip_toml_comment(lines[line_index]).trim();
                if !continuation.is_empty() {
                    combined_value.push(' ');
                    combined_value.push_str(continuation);
                }
            }
        }

        if let Some(draft) = drafts.get_mut(app_id) {
            draft.apply_field(app_id, &key, &combined_value, line_number)?;
        }
        line_index += 1;
    }

    let mut apps = Vec::with_capacity(drafts.len());
    for (id, draft) in drafts {
        apps.push(draft.finish(id)?);
    }

    apps.sort_by(|a, b| {
        a.title
            .to_ascii_lowercase()
            .cmp(&b.title.to_ascii_lowercase())
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(apps)
}

/// Returns `true` when `ch` is a shell metacharacter forbidden in `[mux.apps.<id>].command`.
const fn is_forbidden_command_metachar(ch: char) -> bool {
    matches!(
        ch,
        ';' | '|'
            | '&'
            | '$'
            | '`'
            | '>'
            | '<'
            | '('
            | ')'
            | '{'
            | '}'
            | '\\'
            | '"'
            | '\''
            | '*'
            | '?'
            | '!'
    )
}

/// Validates and normalizes `[mux.apps.<id>].title`.
fn validate_mux_app_title(raw: &str, key: &str) -> Result<String, CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: "title cannot contain control characters".into(),
        });
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: "title cannot be empty".into(),
        });
    }
    if trimmed.chars().count() > MAX_MUX_APP_TITLE_CHARS {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: format!(
                "title exceeds maximum length of {MAX_MUX_APP_TITLE_CHARS} characters"
            ),
        });
    }
    Ok(trimmed.to_string())
}

/// Validates `[mux.apps.<id>].command` as an explicit absolute (`/…`) or home-relative (`~/…`) path without shell metacharacters.
fn validate_mux_app_command(raw: &str, key: &str) -> Result<String, CoreError> {
    if raw.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f) || raw.chars().any(char::is_control) {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: "command cannot contain NUL or control characters".into(),
        });
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: "command cannot be empty".into(),
        });
    }
    if trimmed.len() > MAX_MUX_APP_COMMAND_BYTES {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: format!("command exceeds maximum length of {MAX_MUX_APP_COMMAND_BYTES} bytes"),
        });
    }
    if trimmed.chars().any(is_forbidden_command_metachar) {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: "command cannot contain shell metacharacters".into(),
        });
    }
    let remainder = if let Some(rest) = trimmed.strip_prefix("~/") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix('/') {
        rest
    } else {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: format!(
                "command `{trimmed}` must be an explicit absolute path (`/...`) or home-relative path (`~/...`)"
            ),
        });
    };
    if remainder.is_empty() || remainder.contains('~') {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: format!("command `{trimmed}` must specify a valid executable or .app path"),
        });
    }
    if Path::new(trimmed)
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: "command cannot contain `..` path traversal components".into(),
        });
    }
    let app_bundle = is_app_bundle_path(Path::new(trimmed));
    if app_bundle {
        if trimmed.chars().any(|ch| ch.is_whitespace() && ch != ' ') {
            return Err(CoreError::InvalidConfig {
                key: key.into(),
                message: "command cannot contain tabs or non-space whitespace".into(),
            });
        }
        if trimmed.contains(" -") {
            return Err(CoreError::InvalidConfig {
                key: key.into(),
                message: "command cannot embed CLI flags or shell snippets; pass flags in `args`"
                    .into(),
            });
        }
        let stem = Path::new(trimmed)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::trim)
            .unwrap_or("");
        if stem.is_empty() {
            return Err(CoreError::InvalidConfig {
                key: key.into(),
                message: "app bundle path must have a non-empty bundle name before `.app`".into(),
            });
        }
        for segment in remainder.split('/') {
            if segment.is_empty() || segment != segment.trim() {
                return Err(CoreError::InvalidConfig {
                    key: key.into(),
                    message: "command contains empty or padded path segment".into(),
                });
            }
        }
    } else if trimmed.chars().any(char::is_whitespace) {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: "command cannot contain whitespace; pass arguments in `args`".into(),
        });
    }
    Ok(trimmed.to_string())
}

/// Validates `[mux.apps.<id>].args` for count, size, and zero NUL bytes.
fn validate_mux_app_args(args: &[String], key: &str) -> Result<(), CoreError> {
    if args.len() > MAX_MUX_APP_ARGS {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: format!("args exceeds maximum count of {MAX_MUX_APP_ARGS}"),
        });
    }
    for arg in args {
        if arg.contains('\0') {
            return Err(CoreError::InvalidConfig {
                key: key.into(),
                message: "args entries cannot contain NUL bytes".into(),
            });
        }
        if arg.len() > MAX_MUX_APP_ARG_BYTES {
            return Err(CoreError::InvalidConfig {
                key: key.into(),
                message: format!(
                    "args entry exceeds maximum length of {MAX_MUX_APP_ARG_BYTES} bytes"
                ),
            });
        }
    }
    Ok(())
}

/// Rejects shell executables (`sh`, `bash`, `zsh`, etc.) invoked with `-c` / `--command` (or via `/usr/bin/env`).
fn reject_shell_dash_c_invocation(
    command: &str,
    args: &[String],
    key: &str,
) -> Result<(), CoreError> {
    let basename = Path::new(command)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    if is_disallowed_shell_name(&basename) && args_contain_shell_eval_flag(args) {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: format!(
                "shell command `{basename}` with `-c`/`--command` is forbidden; configure an explicit executable and argv"
            ),
        });
    }

    if basename == "env" {
        let mut iter = args.iter().peekable();
        while let Some(arg) = iter.peek() {
            if arg.starts_with('-') || arg.contains('=') {
                iter.next();
            } else {
                break;
            }
        }
        if let Some(target_cmd) = iter.next() {
            let target_base = Path::new(target_cmd)
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            let remaining: Vec<String> = iter.cloned().collect();
            if is_disallowed_shell_name(&target_base) && args_contain_shell_eval_flag(&remaining) {
                return Err(CoreError::InvalidConfig {
                    key: key.into(),
                    message: format!(
                        "env shell invocation `{target_base}` with `-c`/`--command` is forbidden; configure an explicit executable and argv"
                    ),
                });
            }
        }
    }

    Ok(())
}

/// Returns `true` when `basename` matches a known shell executable name.
fn is_disallowed_shell_name(basename: &str) -> bool {
    DISALLOWED_SHELL_BASENAMES.contains(&basename)
}

/// Returns `true` when `args` contains `-c`, `--command`, or a short-option bundle containing `c` (e.g. `-lc`) prior to `--`.
fn args_contain_shell_eval_flag(args: &[String]) -> bool {
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg == "-c" || arg == "--command" || arg.starts_with("--command=") {
            return true;
        }
        if let Some(short_flags) = arg.strip_prefix('-')
            && !short_flags.starts_with('-')
            && short_flags.chars().all(|ch| ch.is_ascii_alphabetic())
            && short_flags.contains('c')
        {
            return true;
        }
    }
    false
}

/// Validates and trims optional `[mux.apps.<id>].folder`.
fn validate_mux_app_folder(raw: &str, key: &str) -> Result<String, CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: "folder cannot contain control characters".into(),
        });
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: "folder cannot be empty".into(),
        });
    }
    if trimmed.chars().count() > MAX_FOLDER_NAME_CHARS {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: format!("folder exceeds maximum length of {MAX_FOLDER_NAME_CHARS} characters"),
        });
    }
    Ok(trimmed.to_string())
}

/// Expands a validated command path (`/...` or `~/...`) safely against `home_dir`.
fn expand_command_path(
    command: &str,
    home_dir: Option<&Path>,
    key: &str,
) -> Result<PathBuf, CoreError> {
    if let Some(rest) = command.strip_prefix("~/") {
        let Some(home) = home_dir else {
            return Err(CoreError::InvalidConfig {
                key: key.into(),
                message: "cannot expand `~/` command path without a resolved home directory".into(),
            });
        };
        if !home.is_absolute()
            || home
                .as_os_str()
                .as_encoded_bytes()
                .iter()
                .any(u8::is_ascii_control)
            || home
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(CoreError::InvalidConfig {
                key: key.into(),
                message:
                    "home directory path must be an absolute path without `..` or control bytes"
                        .into(),
            });
        }
        return Ok(home.join(rest));
    }
    let path = PathBuf::from(command);
    if !path.is_absolute() {
        return Err(CoreError::InvalidConfig {
            key: key.into(),
            message: format!("command `{command}` must be an absolute path"),
        });
    }
    Ok(path)
}

/// Derives a safe fallback `app_name` from a `.app` bundle stem, `title`, or `id`.
fn derive_fallback_app_name(app: &ConfiguredMuxApp) -> Option<String> {
    let command_path = Path::new(&app.command);
    if is_app_bundle_path(command_path)
        && let Some(stem) = command_path.file_stem().and_then(|s| s.to_str())
        && let Ok(valid) = validate_external_app_name(stem)
    {
        return Some(valid);
    }
    if let Ok(valid) = validate_external_app_name(&app.title) {
        return Some(valid);
    }
    validate_external_app_name(&app.id).ok()
}

/// Safely reads a regular non-symlink, non-world-writable config file up to `MAX_MUX_APPS_CONFIG_BYTES`.
fn read_safe_mux_apps_file(path: &Path) -> Result<Option<String>, CoreError> {
    if path.as_os_str().is_empty()
        || path
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .any(u8::is_ascii_control)
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(CoreError::InvalidConfig {
            key: "mux.apps.config_path".into(),
            message: "config path must be non-empty without '..' or control characters".into(),
        });
    }

    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(CoreError::InvalidConfig {
                key: "mux.apps.config_path".into(),
                message: format!("failed to stat `{}`: {err}", path.display()),
            });
        }
    };
    if !meta.file_type().is_file() {
        return Err(CoreError::InvalidConfig {
            key: "mux.apps.config_path".into(),
            message: format!(
                "config `{}` must be a regular file, not a symlink or directory",
                path.display()
            ),
        });
    }
    #[cfg(unix)]
    if meta.permissions().mode() & 0o002 != 0 {
        return Err(CoreError::InvalidConfig {
            key: "mux.apps.config_path".into(),
            message: format!(
                "refusing to load `[mux.apps.*]` from world-writable config `{}`",
                path.display()
            ),
        });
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
            return Err(CoreError::InvalidConfig {
                key: "mux.apps.config_path".into(),
                message: format!("failed to open `{}`: {err}", path.display()),
            });
        }
    };
    let opened_meta = file.metadata().map_err(|err| CoreError::InvalidConfig {
        key: "mux.apps.config_path".into(),
        message: format!("failed to fstat `{}`: {err}", path.display()),
    })?;
    if !opened_meta.file_type().is_file() {
        return Err(CoreError::InvalidConfig {
            key: "mux.apps.config_path".into(),
            message: format!("config `{}` must be a regular file", path.display()),
        });
    }
    #[cfg(unix)]
    if meta.dev() != opened_meta.dev() || meta.ino() != opened_meta.ino() {
        return Err(CoreError::InvalidConfig {
            key: "mux.apps.config_path".into(),
            message: format!("config `{}` changed identity during open", path.display()),
        });
    }
    #[cfg(unix)]
    if opened_meta.permissions().mode() & 0o002 != 0 {
        return Err(CoreError::InvalidConfig {
            key: "mux.apps.config_path".into(),
            message: format!(
                "refusing to load `[mux.apps.*]` from world-writable config `{}`",
                path.display()
            ),
        });
    }
    if opened_meta.len() > MAX_MUX_APPS_CONFIG_BYTES as u64 {
        return Err(CoreError::InvalidConfig {
            key: "mux.apps.config_path".into(),
            message: format!(
                "config `{}` exceeds maximum {MAX_MUX_APPS_CONFIG_BYTES} bytes",
                path.display()
            ),
        });
    }

    let read_limit = (MAX_MUX_APPS_CONFIG_BYTES as u64).saturating_add(1);
    let mut bytes = Vec::with_capacity(
        usize::try_from(opened_meta.len())
            .unwrap_or(MAX_MUX_APPS_CONFIG_BYTES)
            .min(MAX_MUX_APPS_CONFIG_BYTES),
    );
    file.take(read_limit)
        .read_to_end(&mut bytes)
        .map_err(|err| CoreError::InvalidConfig {
            key: "mux.apps.config_path".into(),
            message: format!("failed to read `{}`: {err}", path.display()),
        })?;
    if bytes.len() > MAX_MUX_APPS_CONFIG_BYTES {
        return Err(CoreError::InvalidConfig {
            key: "mux.apps.config_path".into(),
            message: format!(
                "config `{}` exceeds maximum {MAX_MUX_APPS_CONFIG_BYTES} bytes",
                path.display()
            ),
        });
    }
    let content = String::from_utf8(bytes).map_err(|err| CoreError::InvalidConfig {
        key: "mux.apps.config_path".into(),
        message: format!("config `{}` is not valid UTF-8: {err}", path.display()),
    })?;
    Ok(Some(content))
}

/// Strips a single leading TOML segment (`mux` or `apps`, bare or quoted) and returns the remainder after `.` (or `None` if exact match).
fn strip_toml_segment<'a>(input: &'a str, segment: &str) -> Option<Option<&'a str>> {
    let trimmed = input.trim();
    let double_quoted = format!("\"{segment}\"");
    let single_quoted = format!("'{segment}'");
    for candidate in [segment, double_quoted.as_str(), single_quoted.as_str()] {
        if let Some(after) = trimmed.strip_prefix(candidate) {
            let after_ws = after.trim_start();
            if after_ws.is_empty() {
                return Some(None);
            }
            if let Some(after_dot) = after_ws.strip_prefix('.') {
                return Some(Some(after_dot.trim()));
            }
        }
    }
    None
}

/// Strips the `mux.apps` prefix from a table header, returning `Some(Some(rest))` for `mux.apps.<rest>`, `Some(None)` for bare `mux.apps`, or `None` for foreign tables.
fn strip_mux_apps_table_prefix(section: &str) -> Option<Option<&str>> {
    let after_mux = strip_toml_segment(section, "mux")??;
    strip_toml_segment(after_mux, "apps")
}

/// Returns `true` when `section` names `mux.apps` or a child `mux.apps.*` table.
fn is_mux_apps_table_prefix(section: &str) -> bool {
    strip_mux_apps_table_prefix(section).is_some()
}

/// Parses a `[mux.apps.<id>]` table header into its validated lowercase app slug.
fn parse_mux_apps_section_header(
    trimmed_section: &str,
    line_number: usize,
) -> Result<Option<String>, CoreError> {
    let Some(rest) = strip_mux_apps_table_prefix(trimmed_section) else {
        return Ok(None);
    };
    let Some(trimmed_id) = rest else {
        return Err(CoreError::InvalidConfig {
            key: format!("line {line_number}"),
            message: format!(
                "`[mux.apps]` requires an app id (`[mux.apps.<id>]`) at line {line_number}"
            ),
        });
    };
    if trimmed_id.is_empty() {
        return Err(CoreError::InvalidConfig {
            key: format!("line {line_number}"),
            message: format!("empty app id in `[mux.apps.]` at line {line_number}"),
        });
    }
    let parsed_id = if trimmed_id.starts_with('"') || trimmed_id.starts_with('\'') {
        parse_toml_string(trimmed_id, &format!("line {line_number}"), line_number)?
    } else {
        if trimmed_id.contains('.') {
            return Err(CoreError::InvalidConfig {
                key: format!("line {line_number}"),
                message: format!(
                    "nested sub-table `[mux.apps.{trimmed_id}]` is not supported at line {line_number}"
                ),
            });
        }
        trimmed_id.to_string()
    };
    let validated = validate_mux_app_id(&parsed_id).map_err(|err| CoreError::InvalidConfig {
        key: format!("line {line_number}"),
        message: format!("{err} (line {line_number})"),
    })?;
    Ok(Some(validated))
}

/// Parses a strict TOML boolean (`true` or `false`).
fn parse_toml_bool(raw: &str, key: &str, line_number: usize) -> Result<bool, CoreError> {
    match raw.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(CoreError::InvalidConfig {
            key: key.into(),
            message: format!(
                "expected boolean (`true` or `false`), got `{other}` at line {line_number}"
            ),
        }),
    }
}

/// Mutable draft accumulating validated fields for one `[mux.apps.<id>]` table.
#[derive(Debug)]
struct MuxAppDraft {
    header_line: usize,
    seen_keys: HashSet<String>,
    title: Option<String>,
    command: Option<String>,
    args: Option<Vec<String>>,
    bundle_id: Option<String>,
    app_name: Option<String>,
    folder: Option<String>,
    dock: Option<bool>,
}

impl MuxAppDraft {
    /// Creates an empty draft recorded at `header_line`.
    fn new(header_line: usize) -> Self {
        Self {
            header_line,
            seen_keys: HashSet::new(),
            title: None,
            command: None,
            args: None,
            bundle_id: None,
            app_name: None,
            folder: None,
            dock: None,
        }
    }

    /// Parses, validates, and records one `key = value` field inside `[mux.apps.<app_id>]`.
    fn apply_field(
        &mut self,
        app_id: &str,
        key: &str,
        raw_value: &str,
        line_number: usize,
    ) -> Result<(), CoreError> {
        let qualified_key = format!("mux.apps.{app_id}.{key}");
        if !self.seen_keys.insert(key.to_string()) {
            return Err(CoreError::InvalidConfig {
                key: qualified_key,
                message: format!("duplicate key at line {line_number}"),
            });
        }

        match key {
            "title" => {
                let parsed = parse_toml_string(raw_value, &qualified_key, line_number)?;
                let validated = validate_mux_app_title(&parsed, &qualified_key)?;
                self.title = Some(validated);
            }
            "command" => {
                let parsed = parse_toml_string(raw_value, &qualified_key, line_number)?;
                let validated = validate_mux_app_command(&parsed, &qualified_key)?;
                self.command = Some(validated);
            }
            "args" => {
                let parsed = parse_toml_string_array(raw_value, &qualified_key, line_number)?;
                validate_mux_app_args(&parsed, &qualified_key)?;
                self.args = Some(parsed);
            }
            "bundle_id" => {
                let parsed = parse_toml_string(raw_value, &qualified_key, line_number)?;
                let validated = validate_external_app_bundle_id(&parsed).map_err(|err| {
                    CoreError::InvalidConfig {
                        key: qualified_key.clone(),
                        message: format!("{err} (line {line_number})"),
                    }
                })?;
                self.bundle_id = Some(validated);
            }
            "app_name" => {
                let parsed = parse_toml_string(raw_value, &qualified_key, line_number)?;
                let validated = validate_external_app_name(&parsed).map_err(|err| {
                    CoreError::InvalidConfig {
                        key: qualified_key.clone(),
                        message: format!("{err} (line {line_number})"),
                    }
                })?;
                self.app_name = Some(validated);
            }
            "folder" => {
                let parsed = parse_toml_string(raw_value, &qualified_key, line_number)?;
                let validated = validate_mux_app_folder(&parsed, &qualified_key)?;
                self.folder = Some(validated);
            }
            "dock" => {
                let parsed = parse_toml_bool(raw_value, &qualified_key, line_number)?;
                self.dock = Some(parsed);
            }
            _ => {
                return Err(CoreError::InvalidConfig {
                    key: qualified_key,
                    message: format!("unknown config key at line {line_number}"),
                });
            }
        }
        Ok(())
    }

    /// Finalizes this draft into a validated `ConfiguredMuxApp`, failing loudly when required fields are missing.
    fn finish(self, id: String) -> Result<ConfiguredMuxApp, CoreError> {
        let Some(title) = self.title else {
            return Err(CoreError::InvalidConfig {
                key: format!("mux.apps.{id}.title"),
                message: format!(
                    "missing required `title` for `[mux.apps.{id}]` at line {}",
                    self.header_line
                ),
            });
        };
        let Some(command) = self.command else {
            return Err(CoreError::InvalidConfig {
                key: format!("mux.apps.{id}.command"),
                message: format!(
                    "missing required `command` for `[mux.apps.{id}]` at line {}",
                    self.header_line
                ),
            });
        };
        let args = self.args.unwrap_or_default();
        reject_shell_dash_c_invocation(&command, &args, &format!("mux.apps.{id}.command"))?;
        Ok(ConfiguredMuxApp {
            id,
            title,
            command,
            args,
            bundle_id: self.bundle_id,
            app_name: self.app_name,
            folder: self.folder,
            dock: self.dock.unwrap_or(true),
        })
    }
}
