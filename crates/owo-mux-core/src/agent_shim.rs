//! Shared harness statusline for agents started by typing their name in a Session shell (`#371`).
//!
//! OwO-launched agents get `--settings` from `AgentRegistry::apply_status_line_settings` (`#340`). A typed
//! `claude` / `agy` goes through an OwO-owned PATH wrapper that reuses the same rules, or the user clicks the
//! Micro-Approval toast that writes only the `statusLine` key into their own settings file.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::error::CoreError;
use crate::input::shell_single_quote;
use crate::json::{JsonValue, parse_json};
use crate::session_persistence::write_text_file_atomic;
use crate::system_metrics::resolve_owo_home_from_env;

/// Claude Code plugin cache holding one directory per installed owo-harness version, relative to `$HOME`.
const HARNESS_PLUGIN_CACHE: &str = ".claude/plugins/cache/owo-harness/owo-harness";
/// Statusline script inside a harness checkout or plugin version directory.
const HARNESS_STATUS_LINE_SCRIPT: &str = "tools/statusline/statusline.py";

/// Returns the `{"type":"command","command":"'<script>'"}` statusLine object, or `None` for a non-UTF-8 path.
pub(crate) fn status_line_settings_value(script: &Path) -> Option<JsonValue> {
    Some(JsonValue::Object(BTreeMap::from([
        ("type".to_string(), JsonValue::String("command".to_string())),
        (
            "command".to_string(),
            JsonValue::String(shell_single_quote(script.to_str()?)),
        ),
    ])))
}

/// Resolves the harness `statusline.py` to run: the newest installed, non-orphaned owo-harness plugin version (numeric
/// `MAJOR.MINOR.PATCH` order, never a hard-coded version), else the `$OWO_HOME` harness clone (`#340`).
pub fn resolve_harness_status_line_script(
    home: &Path,
    owo_home_env: Option<&str>,
) -> Option<PathBuf> {
    let newest_plugin = fs::read_dir(home.join(HARNESS_PLUGIN_CACHE))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let version = parse_version(entry.file_name().to_str()?)?;
            let script = entry.path().join(HARNESS_STATUS_LINE_SCRIPT);
            // Claude Code marks superseded plugin versions with `.orphaned_at` before pruning them.
            let live = script.is_file() && !entry.path().join(".orphaned_at").exists();
            live.then_some((version, script))
        })
        .max_by(|(left, _), (right, _)| left.cmp(right))
        .map(|(_, script)| script);
    newest_plugin.or_else(|| {
        Some(
            resolve_owo_home_from_env(owo_home_env, home)
                .join("harness")
                .join(HARNESS_STATUS_LINE_SCRIPT),
        )
        .filter(|script| script.is_file())
    })
}

/// Parses a numeric `MAJOR.MINOR.PATCH` directory name; anything else (pre-releases included) is skipped.
fn parse_version(name: &str) -> Option<Vec<u64>> {
    name.split('.')
        .map(|part| part.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()
}

/// Finds the real `name` executable on `path_var`, skipping `shim_dir` and anything that resolves into it, so
/// the wrapper can never exec itself.
pub fn find_real_agent_binary(name: &str, path_var: &OsStr, shim_dir: &Path) -> Option<PathBuf> {
    let shim_dir = fs::canonicalize(shim_dir).unwrap_or_else(|_| shim_dir.to_path_buf());
    std::env::split_paths(path_var)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(name))
        .find(|candidate| {
            let Ok(resolved) = fs::canonicalize(candidate) else {
                return false;
            };
            let executable = fs::metadata(&resolved)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
            executable && resolved.parent() != Some(shim_dir.as_path())
        })
}

/// Inserts only a `statusLine` key running `script` into the settings JSON object `raw`, leaving every other
/// byte as written; a blank file counts as `{}`. `Ok(None)` when a `statusLine` key already exists; an error when
/// `raw` is not a plain JSON object (comments included), so nothing is ever written over a file OwO can't read.
pub fn insert_status_line_into_settings(
    raw: &str,
    script: &Path,
) -> Result<Option<String>, CoreError> {
    let raw = if raw.trim().is_empty() { "{}\n" } else { raw };
    let invalid = |detail: &str| CoreError::backend("edit statusLine settings", detail);
    let parsed = parse_json(raw).map_err(|err| invalid(&err.to_string()))?;
    if parsed.as_object().is_none() {
        return Err(invalid("settings are not a JSON object"));
    }
    if parsed.get("statusLine").is_some() {
        return Ok(None);
    }
    let value = status_line_settings_value(script)
        .ok_or_else(|| invalid("statusline script path is not UTF-8"))?;
    let close = raw
        .rfind('}')
        .ok_or_else(|| invalid("settings object has no closing brace"))?;
    let body = raw[..close].trim_end();
    let separator = if body.ends_with('{') { "" } else { "," };
    let entry = format!(
        "{separator}\n  \"statusLine\": {}\n",
        value.to_json_string()
    );
    Ok(Some(format!("{body}{entry}{}", &raw[close..])))
}

/// Adds the `statusLine` key to the settings file at `path` (created when missing; a symlink is followed and its
/// target edited) with an atomic same-directory rename that keeps the file's mode. Returns `false` when a
/// `statusLine` key already exists.
pub fn enable_status_line_in_settings_file(path: &Path, script: &Path) -> Result<bool, CoreError> {
    let target = match fs::canonicalize(path) {
        Ok(target) => target,
        Err(err) if err.kind() == io::ErrorKind::NotFound => path.to_path_buf(),
        Err(err) => return Err(CoreError::backend("resolve settings path", err.to_string())),
    };
    let raw = match fs::read_to_string(&target) {
        Ok(raw) => raw,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(CoreError::backend("read settings", err.to_string())),
    };
    let Some(edited) = insert_status_line_into_settings(&raw, script)? else {
        return Ok(false);
    };
    let mode = fs::metadata(&target).ok().map(|meta| meta.permissions());
    write_text_file_atomic(&target, &edited).map_err(|(context, err)| {
        CoreError::backend("write settings", format!("{context}: {err}"))
    })?;
    if let Some(mode) = mode {
        fs::set_permissions(&target, mode)
            .map_err(|err| CoreError::backend("restore settings mode", err.to_string()))?;
    }
    Ok(true)
}
