use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use owo_mux_core::{
    DropPathError, RemoteHostConfig, build_ssh_multiplexed_command_args, format_shell_path,
    is_valid_absolute_remote_dir, shell_single_quote,
};

use crate::macos_qos::{ThreadQosClass, apply_thread_qos};

/// Subdirectory under the resolved staging root holding per-drop folders.
pub const DROP_STAGING_SUBDIR: &str = "owo-mux-drops";
/// Stdout marker emitted by the remote staging script with the resolved absolute drop directory.
const REMOTE_DROP_DIR_MARKER: &str = "OWO_MUX_DROP_DIR:";
/// First numeric subdirectory name used when a drop contains colliding basenames (`2/`, `3/`, ...).
const FIRST_COLLISION_SLOT_INDEX: u64 = 2;
/// Maximum stderr bytes captured from local `tar` and remote `ssh` for diagnostics to keep memory usage bounded.
const MAX_TRANSFER_STDERR_BYTES: u64 = 16 * 1024;
/// Maximum stdout bytes captured from remote `ssh` staging commands (which only emit `OWO_MUX_DROP_DIR:<path>`).
const MAX_TRANSFER_STDOUT_BYTES: u64 = 64 * 1024;
/// Maximum total payload size (256 MiB) allowed for a single remote SSH drop transfer.
pub const MAX_REMOTE_DROP_TRANSFER_BYTES: u64 = 256 * 1024 * 1024;
/// Default wall-clock timeout for a remote SSH `tar` staging transfer so wedged `ControlPersist`
/// connections fail cleanly instead of hanging forever.
pub const DEFAULT_REMOTE_DROP_TRANSFER_TIMEOUT: Duration = Duration::from_secs(60);
/// Poll interval while waiting for remote transfer child processes against the wall-clock deadline.
const TRANSFER_POLL_INTERVAL: Duration = Duration::from_millis(10);
/// Maximum age (24 hours) for cached materialized drop files before best-effort pruning.
const DROP_CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Typed errors returned while validating or staging dropped files and folders (`PROG-069`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileDropError {
    /// No paths were supplied in the drop payload.
    EmptyDrop,
    /// A local or configured staging path failed validation before any transfer ran.
    InvalidPath { path: String, reason: String },
    /// A dropped local file or directory was missing, special (FIFO/device), or unreadable before transfer started.
    LocalSourceUnavailable { path: String, message: String },
    /// The total local payload size exceeded the bounded remote staging cap.
    TransferTooLarge { size_bytes: u64, max_bytes: u64 },
    /// The generated or supplied unique drop identifier contained unsafe characters or overflowed.
    InvalidDropId(String),
    /// Local `tar` streaming or remote `ssh` extraction failed.
    TransferFailed { host: String, message: String },
    /// A resolved remote path could not be shell-formatted safely.
    InvalidRemotePath(DropPathError),
}

impl fmt::Display for FileDropError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyDrop => write!(f, "no files or folders were dropped"),
            Self::InvalidPath { path, reason } => {
                write!(f, "invalid drop path {path:?}: {reason}")
            }
            Self::LocalSourceUnavailable { path, message } => {
                write!(f, "cannot read dropped path {path:?}: {message}")
            }
            Self::TransferTooLarge {
                size_bytes,
                max_bytes,
            } => write!(
                f,
                "dropped payload is too large to stage ({size_bytes} bytes exceeds {max_bytes}-byte limit)"
            ),
            Self::InvalidDropId(drop_id) => write!(f, "invalid drop staging id {drop_id:?}"),
            Self::TransferFailed { host, message } => {
                write!(f, "failed to stage dropped file(s) to {host}: {message}")
            }
            Self::InvalidRemotePath(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for FileDropError {}

impl From<DropPathError> for FileDropError {
    fn from(value: DropPathError) -> Self {
        Self::InvalidRemotePath(value)
    }
}

/// Planned remote staging slot for one dropped local file or directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedDropEntry {
    /// Absolute local parent directory passed to `tar -C`.
    pub local_parent: PathBuf,
    /// Preserved original filename or directory basename.
    pub basename: String,
    /// Optional collision-avoidance subdirectory (`"2"`, `"3"`, ...) when a basename repeats in one drop.
    pub slot_subdir: Option<String>,
}

/// Completed remote staging outcome ready to paste into the originally targeted terminal Session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedRemoteDrop {
    /// Resolved absolute per-drop directory created on the remote Host.
    pub remote_drop_dir: String,
    /// Resolved absolute remote paths in the original drop order.
    pub remote_paths: Vec<String>,
    /// Space-joined, POSIX-shell-escaped string ready for `send_paste_to_session`.
    pub formatted_paste: String,
}

/// Generates a unique, filesystem-safe drop identifier combining epoch milliseconds, PID, and a monotonic sequence.
pub fn next_drop_id(sequence: u64) -> String {
    let epoch_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    format!("drop-{epoch_ms}-{}-{sequence}", std::process::id())
}

/// Resolves the local cache directory (`~/Library/Caches/owo-mux/drops`) used to materialize
/// promised files and raw pasteboard screenshots before local or remote terminal drop delivery.
pub fn default_drop_cache_dir() -> Result<PathBuf, FileDropError> {
    let home = std::env::var_os("HOME").filter(|value| !value.is_empty()).ok_or_else(|| {
        FileDropError::LocalSourceUnavailable {
            path: "~/Library/Caches/owo-mux/drops".into(),
            message: "HOME environment variable is unset".into(),
        }
    })?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("Caches")
        .join("owo-mux")
        .join("drops"))
}

/// Ensures `cache_dir` exists as a real directory (not a symlink) with owner-only (`0700`) permissions on Unix.
pub fn ensure_drop_cache_dir(cache_dir: &Path) -> Result<(), FileDropError> {
    if let Ok(meta) = fs::symlink_metadata(cache_dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(FileDropError::LocalSourceUnavailable {
                path: cache_dir.display().to_string(),
                message: "drop cache path must be a real directory, not a symlink or file".into(),
            });
        }
    } else {
        fs::create_dir_all(cache_dir).map_err(|err| FileDropError::LocalSourceUnavailable {
            path: cache_dir.display().to_string(),
            message: format!("failed to create drop cache directory: {err}"),
        })?;
    }
    #[cfg(unix)]
    fs::set_permissions(cache_dir, fs::Permissions::from_mode(0o700)).map_err(|err| {
        FileDropError::LocalSourceUnavailable {
            path: cache_dir.display().to_string(),
            message: format!("failed to set 0700 permissions on drop cache directory: {err}"),
        }
    })?;
    prune_stale_drop_cache_entries(cache_dir, DROP_CACHE_TTL);
    Ok(())
}

/// Best-effort removes materialized drop cache files and per-drop subdirectories older than `max_age`.
pub fn prune_stale_drop_cache_entries(cache_dir: &Path, max_age: Duration) {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let Ok(age) = now.duration_since(modified) else {
            continue;
        };
        if age < max_age {
            continue;
        }
        let path = entry.path();
        if meta.file_type().is_dir() && !meta.file_type().is_symlink() {
            let _ = fs::remove_dir_all(&path);
        } else {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Creates a unique, owner-only (`0700`) per-drop subdirectory (`<cache_dir>/<drop_id>`) so
/// `NSFilePromiseReceiver` materializations never collide on repeated filenames or race with remote `tar`.
pub fn create_per_drop_cache_subdir(
    cache_dir: &Path,
    drop_id: &str,
) -> Result<PathBuf, FileDropError> {
    validate_drop_id(drop_id)?;
    ensure_drop_cache_dir(cache_dir)?;
    let subdir = cache_dir.join(drop_id);
    fs::create_dir(&subdir).map_err(|err| FileDropError::LocalSourceUnavailable {
        path: subdir.display().to_string(),
        message: format!("failed to create per-drop cache directory: {err}"),
    })?;
    #[cfg(unix)]
    fs::set_permissions(&subdir, fs::Permissions::from_mode(0o700)).map_err(|err| {
        let _ = fs::remove_dir(&subdir);
        FileDropError::LocalSourceUnavailable {
            path: subdir.display().to_string(),
            message: format!("failed to set 0700 permissions on per-drop cache directory: {err}"),
        }
    })?;
    Ok(subdir)
}

/// Best-effort removes materialized files inside `cache_dir` (and their empty per-drop parent
/// subdirectory) after a remote SSH upload completes, leaving user paths outside `cache_dir` untouched.
pub fn cleanup_materialized_drop_paths(paths: &[PathBuf], cache_dir: &Path) {
    let canonical_cache = fs::canonicalize(cache_dir).unwrap_or_else(|_| cache_dir.to_path_buf());
    for path in paths {
        let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        let inside_cache =
            (resolved.starts_with(&canonical_cache) && resolved != canonical_cache)
                || (path.starts_with(cache_dir) && path != cache_dir);
        if !inside_cache {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&resolved) {
            if meta.file_type().is_dir() && !meta.file_type().is_symlink() {
                let _ = fs::remove_dir_all(&resolved);
            } else {
                let _ = fs::remove_file(&resolved);
            }
        }
        if let Some(parent) = resolved.parent()
            && parent != canonical_cache
            && parent.parent() == Some(canonical_cache.as_path())
        {
            let _ = fs::remove_dir(parent);
        }
    }
}

/// Writes raw PNG screenshot bytes into a timestamped `0600` file inside `cache_dir`.
pub fn materialize_dropped_image_png(
    cache_dir: &Path,
    png_bytes: &[u8],
    sequence: u64,
) -> Result<PathBuf, FileDropError> {
    if png_bytes.is_empty() {
        return Err(FileDropError::EmptyDrop);
    }
    ensure_drop_cache_dir(cache_dir)?;

    let epoch_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let file_path = cache_dir.join(format!(
        "screenshot-{epoch_ms}-{}-{sequence}.png",
        std::process::id()
    ));

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);

    let mut file = options
        .open(&file_path)
        .map_err(|err| FileDropError::LocalSourceUnavailable {
            path: file_path.display().to_string(),
            message: format!("failed to create dropped image file: {err}"),
        })?;
    if let Err(err) = file.write_all(png_bytes) {
        drop(file);
        let _ = fs::remove_file(&file_path);
        return Err(FileDropError::LocalSourceUnavailable {
            path: file_path.display().to_string(),
            message: format!("failed to write dropped image file: {err}"),
        });
    }
    Ok(file_path)
}

/// Formats the non-blocking terminal status pill displayed while remote drop transfers are in flight.
pub fn format_staging_status_banner(active_hosts: &[&str]) -> Option<String> {
    let first = *active_hosts.first()?;
    let active_count = active_hosts.len();
    if active_count == 1 {
        return Some(format!("Staging dropped file(s) to {first}..."));
    }
    if active_hosts.iter().all(|host| *host == first) {
        Some(format!(
            "Staging dropped file(s) to {first} ({active_count} active)..."
        ))
    } else {
        Some(format!(
            "Staging dropped file(s) ({active_count} active)..."
        ))
    }
}

/// Plans collision-free remote staging slots for absolute local `paths`, preserving every original basename
/// and isolating case-only basename collisions cleanly for case-insensitive APFS Hosts.
pub fn plan_drop_entries(paths: &[PathBuf]) -> Result<Vec<StagedDropEntry>, FileDropError> {
    if paths.is_empty() {
        return Err(FileDropError::EmptyDrop);
    }

    let mut validated = Vec::with_capacity(paths.len());
    for path in paths {
        let raw = path.to_str().ok_or_else(|| FileDropError::InvalidPath {
            path: path.display().to_string(),
            reason: "path contains non-UTF-8 bytes".into(),
        })?;
        if raw.is_empty() {
            return Err(FileDropError::InvalidPath {
                path: raw.to_string(),
                reason: "path cannot be empty".into(),
            });
        }
        if !path.is_absolute() {
            return Err(FileDropError::InvalidPath {
                path: raw.to_string(),
                reason: "path must be absolute".into(),
            });
        }
        if raw.chars().any(char::is_control) {
            return Err(FileDropError::InvalidPath {
                path: raw.to_string(),
                reason: "path contains an unsafe control character".into(),
            });
        }
        let basename = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| FileDropError::InvalidPath {
                path: raw.to_string(),
                reason: "path must name a file or folder (cannot be filesystem root)".into(),
            })?;
        let local_parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .ok_or_else(|| FileDropError::InvalidPath {
                path: raw.to_string(),
                reason: "path must have a parent directory".into(),
            })?
            .to_path_buf();
        validated.push((local_parent, basename.to_string()));
    }

    let mut claimed_top_level: HashSet<String> = HashSet::with_capacity(validated.len());
    let mut is_duplicate = vec![false; validated.len()];
    for (idx, (_, basename)) in validated.iter().enumerate() {
        if !claimed_top_level.insert(basename.to_lowercase()) {
            is_duplicate[idx] = true;
        }
    }

    let mut next_slot = FIRST_COLLISION_SLOT_INDEX;
    let mut entries = Vec::with_capacity(validated.len());
    for ((local_parent, basename), duplicate) in validated.into_iter().zip(is_duplicate) {
        let slot_subdir = if duplicate {
            let mut candidate = next_slot.to_string();
            while !claimed_top_level.insert(candidate.clone()) {
                next_slot = next_slot.checked_add(1).ok_or_else(|| {
                    FileDropError::InvalidDropId("collision slot overflow".into())
                })?;
                candidate = next_slot.to_string();
            }
            next_slot = next_slot
                .checked_add(1)
                .ok_or_else(|| FileDropError::InvalidDropId("collision slot overflow".into()))?;
            Some(candidate)
        } else {
            None
        };
        entries.push(StagedDropEntry {
            local_parent,
            basename,
            slot_subdir,
        });
    }

    Ok(entries)
}

/// Computes the resolved remote absolute path for every planned entry under `remote_drop_dir`.
pub fn build_staged_remote_paths(
    remote_drop_dir: &str,
    entries: &[StagedDropEntry],
) -> Result<Vec<String>, FileDropError> {
    let trimmed_root = normalize_remote_dir(remote_drop_dir)?;
    let mut paths = Vec::with_capacity(entries.len());
    for entry in entries {
        let prefix = if trimmed_root == "/" {
            ""
        } else {
            trimmed_root
        };
        let remote_path = match &entry.slot_subdir {
            Some(slot) => format!("{prefix}/{slot}/{}", entry.basename),
            None => format!("{prefix}/{}", entry.basename),
        };
        paths.push(remote_path);
    }
    Ok(paths)
}

/// Builds local `tar` arguments streaming every entry in `entries` to stdout, dereferencing top-level symlinks (`-H`),
/// omitting macOS `LIBARCHIVE.xattr.*` headers (`--no-xattrs`), and prefixing `./` so filenames starting with `-` are
/// never parsed as options.
pub fn build_local_tar_args(entries: &[&StagedDropEntry]) -> Vec<OsString> {
    let mut args = Vec::with_capacity(4 + entries.len() * 3);
    #[cfg(target_os = "macos")]
    args.push(OsString::from("--no-xattrs"));
    args.push(OsString::from("-H"));
    args.push(OsString::from("-cf"));
    args.push(OsString::from("-"));
    for entry in entries {
        args.push(OsString::from("-C"));
        args.push(entry.local_parent.as_os_str().to_os_string());
        args.push(OsString::from(format!("./{}", entry.basename)));
    }
    args
}

/// Builds the remote POSIX shell script that enforces `umask 077`, resolves the staging directory,
/// creates `<base>/<drop_id>`, extracts the incoming `tar` archive from stdin, and prints `OWO_MUX_DROP_DIR:<dest>`.
pub fn build_remote_staging_script(
    drop_id: &str,
    custom_staging_dir: Option<&str>,
) -> Result<String, FileDropError> {
    validate_drop_id(drop_id)?;

    let base_assignment = match custom_staging_dir {
        Some(custom) => {
            let normalized = normalize_remote_dir(custom)?;
            let quoted_custom = shell_single_quote(normalized);
            format!("base={quoted_custom}")
        }
        None => {
            format!(
                "tmp_root=\"${{TMPDIR:-/tmp}}\"; \
                 case \"$tmp_root\" in /*) ;; *) tmp_root=/tmp ;; esac; \
                 while [ \"$tmp_root\" != \"/\" ] && [ \"${{tmp_root%/}}\" != \"$tmp_root\" ]; do tmp_root=\"${{tmp_root%/}}\"; done; \
                 if [ \"$tmp_root\" = \"/\" ]; then base=\"/{DROP_STAGING_SUBDIR}\"; else base=\"$tmp_root/{DROP_STAGING_SUBDIR}\"; fi"
            )
        }
    };

    let inner = format!(
        "set -e; \
         umask 077; \
         {base_assignment}; \
         if [ \"$base\" = \"/\" ]; then dest=\"/{drop_id}\"; else dest=\"$base/{drop_id}\"; fi; \
         mkdir -p \"$dest\"; \
         tar -xf - -C \"$dest\"; \
         printf '{REMOTE_DROP_DIR_MARKER}%s\\n' \"$dest\""
    );
    Ok(format!("sh -c {}", shell_single_quote(&inner)))
}

/// Builds the follow-up remote POSIX shell script extracting one colliding basename entry into `<remote_drop_dir>/<slot_subdir>`.
pub fn build_remote_subdir_extract_script(
    remote_drop_dir: &str,
    slot_subdir: &str,
) -> Result<String, FileDropError> {
    let trimmed_root = normalize_remote_dir(remote_drop_dir)?;
    if slot_subdir.is_empty() || !slot_subdir.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Err(FileDropError::InvalidDropId(slot_subdir.to_string()));
    }
    let target_dir = if trimmed_root == "/" {
        format!("/{slot_subdir}")
    } else {
        format!("{trimmed_root}/{slot_subdir}")
    };
    let quoted_target = shell_single_quote(&target_dir);
    let inner = format!("set -e; umask 077; mkdir -p {quoted_target}; tar -xf - -C {quoted_target}");
    Ok(format!("sh -c {}", shell_single_quote(&inner)))
}

/// Builds non-interactive OpenSSH arguments reusing the Host's warm one-off command `ControlPersist` socket.
pub fn build_remote_staging_ssh_args(
    ssh_alias: &str,
    remote_host_config: Option<&RemoteHostConfig>,
    remote_command: &str,
) -> Vec<String> {
    build_ssh_multiplexed_command_args(ssh_alias, remote_host_config, remote_command)
}

/// Parses the resolved absolute remote drop directory from the `OWO_MUX_DROP_DIR:<path>` marker line.
pub fn parse_remote_staging_dir(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(REMOTE_DROP_DIR_MARKER))
        .map(|raw| raw.trim_end_matches('\r'))
        .filter(|path| is_valid_absolute_remote_dir(path))
        .map(ToString::to_string)
}

/// Stages local `paths` onto remote SSH Host `ssh_alias` over its warm `ControlPersist` socket.
pub fn stage_dropped_paths_to_remote(
    paths: &[PathBuf],
    ssh_alias: &str,
    host_display_label: &str,
    remote_host_config: Option<&RemoteHostConfig>,
    drop_id: &str,
) -> Result<StagedRemoteDrop, FileDropError> {
    let custom_staging_dir = remote_host_config.and_then(|cfg| cfg.drop_staging_dir.as_deref());
    stage_dropped_paths_with_executor(
        paths,
        host_display_label,
        drop_id,
        custom_staging_dir,
        |remote_script| {
            let ssh_args =
                build_remote_staging_ssh_args(ssh_alias, remote_host_config, remote_script);
            let mut cmd = Command::new("ssh");
            cmd.args(&ssh_args);
            cmd
        },
    )
}

/// Validates local sources (`PROG-064`) and streams `tar` archives into receiver commands built by `build_receiver`
/// using `DEFAULT_REMOTE_DROP_TRANSFER_TIMEOUT`.
pub fn stage_dropped_paths_with_executor<F>(
    paths: &[PathBuf],
    host_display_label: &str,
    drop_id: &str,
    custom_staging_dir: Option<&str>,
    build_receiver: F,
) -> Result<StagedRemoteDrop, FileDropError>
where
    F: FnMut(&str) -> Command,
{
    stage_dropped_paths_with_executor_timeout(
        paths,
        host_display_label,
        drop_id,
        custom_staging_dir,
        DEFAULT_REMOTE_DROP_TRANSFER_TIMEOUT,
        build_receiver,
    )
}

/// Validates local sources (`PROG-064`) and streams `tar` archives into receiver commands built by `build_receiver`,
/// enforcing an overall wall-clock `timeout` across all staging batches.
pub fn stage_dropped_paths_with_executor_timeout<F>(
    paths: &[PathBuf],
    host_display_label: &str,
    drop_id: &str,
    custom_staging_dir: Option<&str>,
    timeout: Duration,
    mut build_receiver: F,
) -> Result<StagedRemoteDrop, FileDropError>
where
    F: FnMut(&str) -> Command,
{
    let entries = plan_drop_entries(paths)?;
    validate_local_sources(paths)?;
    let deadline = Instant::now() + timeout;

    let primary_script = build_remote_staging_script(drop_id, custom_staging_dir)?;
    let primary_batch: Vec<&StagedDropEntry> = entries
        .iter()
        .filter(|entry| entry.slot_subdir.is_none())
        .collect();
    let primary_stdout = stream_tar_batch_with_deadline(
        &primary_batch,
        host_display_label,
        build_receiver(&primary_script),
        deadline,
        timeout,
    )?;
    let remote_drop_dir =
        parse_remote_staging_dir(&primary_stdout).ok_or_else(|| FileDropError::TransferFailed {
            host: host_display_label.to_string(),
            message: "remote host did not report staging directory path".into(),
        })?;

    for entry in &entries {
        if let Some(slot_subdir) = entry.slot_subdir.as_deref() {
            let sub_script = build_remote_subdir_extract_script(&remote_drop_dir, slot_subdir)?;
            let _ = stream_tar_batch_with_deadline(
                &[entry],
                host_display_label,
                build_receiver(&sub_script),
                deadline,
                timeout,
            )?;
        }
    }

    let remote_paths = build_staged_remote_paths(&remote_drop_dir, &entries)?;
    let mut formatted_parts = Vec::with_capacity(remote_paths.len());
    for remote_path in &remote_paths {
        formatted_parts.push(format_shell_path(remote_path)?);
    }

    Ok(StagedRemoteDrop {
        remote_drop_dir,
        remote_paths,
        formatted_paste: formatted_parts.join(" "),
    })
}

/// Checks that every dropped local path is an existing, readable regular file or directory and
/// enforces the bounded pre-flight transfer size limit (`MAX_REMOTE_DROP_TRANSFER_BYTES`).
fn validate_local_sources(paths: &[PathBuf]) -> Result<(), FileDropError> {
    let _ = validate_local_drop_total_bytes(paths, MAX_REMOTE_DROP_TRANSFER_BYTES)?;
    Ok(())
}

/// Validates local drop sources and sums their total payload size, failing early with
/// `FileDropError::TransferTooLarge` as soon as the cumulative byte count exceeds `max_bytes`.
pub fn validate_local_drop_total_bytes(
    paths: &[PathBuf],
    max_bytes: u64,
) -> Result<u64, FileDropError> {
    let mut total_bytes: u64 = 0;
    for path in paths {
        let meta = fs::metadata(path).map_err(|err| FileDropError::LocalSourceUnavailable {
            path: path.display().to_string(),
            message: err.to_string(),
        })?;
        if meta.is_dir() {
            accumulate_dir_bytes(path, &mut total_bytes, max_bytes)?;
        } else if meta.is_file() {
            fs::File::open(path).map_err(|err| FileDropError::LocalSourceUnavailable {
                path: path.display().to_string(),
                message: err.to_string(),
            })?;
            total_bytes = total_bytes.saturating_add(meta.len());
            if total_bytes > max_bytes {
                return Err(FileDropError::TransferTooLarge {
                    size_bytes: total_bytes,
                    max_bytes,
                });
            }
        } else {
            return Err(FileDropError::LocalSourceUnavailable {
                path: path.display().to_string(),
                message: "only regular files and directories can be staged".into(),
            });
        }
    }
    Ok(total_bytes)
}

/// Recursively sums regular file sizes inside `dir` without following nested symlinks (matching `tar -H`).
fn accumulate_dir_bytes(
    dir: &Path,
    total_bytes: &mut u64,
    max_bytes: u64,
) -> Result<(), FileDropError> {
    let entries = fs::read_dir(dir).map_err(|err| FileDropError::LocalSourceUnavailable {
        path: dir.display().to_string(),
        message: err.to_string(),
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| FileDropError::LocalSourceUnavailable {
            path: dir.display().to_string(),
            message: err.to_string(),
        })?;
        let child_path = entry.path();
        let meta =
            fs::symlink_metadata(&child_path).map_err(|err| FileDropError::LocalSourceUnavailable {
                path: child_path.display().to_string(),
                message: err.to_string(),
            })?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            accumulate_dir_bytes(&child_path, total_bytes, max_bytes)?;
        } else if meta.is_file() {
            *total_bytes = total_bytes.saturating_add(meta.len());
            if *total_bytes > max_bytes {
                return Err(FileDropError::TransferTooLarge {
                    size_bytes: *total_bytes,
                    max_bytes,
                });
            }
        }
    }
    Ok(())
}

/// Pipes `tar -H -cf -` for `batch` directly into `receiver`'s stdin without deadlocking on pipe FDs or stderr,
/// killing and reaping both child processes if `deadline` elapses.
fn stream_tar_batch_with_deadline(
    batch: &[&StagedDropEntry],
    host_display_label: &str,
    mut receiver: Command,
    deadline: Instant,
    timeout: Duration,
) -> Result<String, FileDropError> {
    if Instant::now() >= deadline {
        return Err(FileDropError::TransferFailed {
            host: host_display_label.to_string(),
            message: format!("remote drop transfer timed out after {}ms", timeout.as_millis()),
        });
    }

    let tar_args = build_local_tar_args(batch);
    let mut tar_child = Command::new("tar")
        .env("COPYFILE_DISABLE", "1")
        .args(&tar_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| FileDropError::TransferFailed {
            host: host_display_label.to_string(),
            message: format!("failed to spawn local tar: {err}"),
        })?;

    let Some(tar_stdout) = tar_child.stdout.take() else {
        let _ = tar_child.kill();
        let _ = tar_child.wait();
        return Err(FileDropError::TransferFailed {
            host: host_display_label.to_string(),
            message: "local tar stdout pipe unavailable".into(),
        });
    };
    let tar_stderr = tar_child.stderr.take();

    let mut receiver_child = match receiver
        .stdin(Stdio::from(tar_stdout))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            drop(receiver);
            let _ = tar_child.kill();
            let _ = tar_child.wait();
            return Err(FileDropError::TransferFailed {
                host: host_display_label.to_string(),
                message: format!("failed to spawn remote transfer command: {err}"),
            });
        }
    };
    drop(receiver);

    let receiver_stdout = receiver_child.stdout.take();
    let receiver_stderr = receiver_child.stderr.take();

    let (receiver_status_result, receiver_stdout_bytes, receiver_stderr_bytes, tar_status_result, tar_stderr_bytes) =
        std::thread::scope(|scope| {
            let tar_stderr_reader = scope.spawn(move || -> Vec<u8> {
                apply_thread_qos(ThreadQosClass::Background);
                let mut buffer = Vec::new();
                if let Some(reader) = tar_stderr {
                    let _ = reader
                        .take(MAX_TRANSFER_STDERR_BYTES)
                        .read_to_end(&mut buffer);
                }
                buffer
            });
            let recv_stdout_reader = scope.spawn(move || -> Vec<u8> {
                apply_thread_qos(ThreadQosClass::Background);
                let mut buffer = Vec::new();
                if let Some(reader) = receiver_stdout {
                    let _ = reader
                        .take(MAX_TRANSFER_STDOUT_BYTES)
                        .read_to_end(&mut buffer);
                }
                buffer
            });
            let recv_stderr_reader = scope.spawn(move || -> Vec<u8> {
                apply_thread_qos(ThreadQosClass::Background);
                let mut buffer = Vec::new();
                if let Some(reader) = receiver_stderr {
                    let _ = reader
                        .take(MAX_TRANSFER_STDERR_BYTES)
                        .read_to_end(&mut buffer);
                }
                buffer
            });

            let mut timed_out = false;
            let receiver_status = loop {
                match receiver_child.try_wait() {
                    Ok(Some(status)) => break Ok(status),
                    Ok(None) => {
                        let now = Instant::now();
                        if now >= deadline {
                            timed_out = true;
                            let _ = receiver_child.kill();
                            let _ = tar_child.kill();
                            let _ = receiver_child.wait();
                            let _ = tar_child.wait();
                            break Err(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                format!(
                                    "remote drop transfer timed out after {}ms",
                                    timeout.as_millis()
                                ),
                            ));
                        }
                        let remaining = deadline.saturating_duration_since(now);
                        std::thread::sleep(remaining.min(TRANSFER_POLL_INTERVAL));
                    }
                    Err(err) => {
                        let _ = receiver_child.kill();
                        let _ = tar_child.kill();
                        let _ = receiver_child.wait();
                        let _ = tar_child.wait();
                        break Err(err);
                    }
                }
            };

            let tar_status = if timed_out {
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "local tar killed after remote transfer timeout",
                ))
            } else {
                let receiver_failed = receiver_status
                    .as_ref()
                    .map_or(true, |status| !status.success());
                if receiver_failed {
                    let _ = tar_child.kill();
                }
                loop {
                    match tar_child.try_wait() {
                        Ok(Some(status)) => break Ok(status),
                        Ok(None) => {
                            let now = Instant::now();
                            if now >= deadline {
                                let _ = tar_child.kill();
                                let _ = tar_child.wait();
                                break Err(std::io::Error::new(
                                    std::io::ErrorKind::TimedOut,
                                    format!(
                                        "local tar timed out after {}ms",
                                        timeout.as_millis()
                                    ),
                                ));
                            }
                            let remaining = deadline.saturating_duration_since(now);
                            std::thread::sleep(remaining.min(TRANSFER_POLL_INTERVAL));
                        }
                        Err(err) => break Err(err),
                    }
                }
            };

            let recv_out = recv_stdout_reader.join().unwrap_or_default();
            let recv_err = recv_stderr_reader.join().unwrap_or_default();
            let tar_err = tar_stderr_reader.join().unwrap_or_default();
            (receiver_status, recv_out, recv_err, tar_status, tar_err)
        });

    let receiver_status = receiver_status_result.map_err(|err| FileDropError::TransferFailed {
        host: host_display_label.to_string(),
        message: err.to_string(),
    })?;

    if !receiver_status.success() {
        let remote_detail = extract_output_detail(&receiver_stderr_bytes, &receiver_stdout_bytes)
            .unwrap_or_else(|| format!("remote transfer exited with {receiver_status}"));
        let detail = match extract_output_detail(&tar_stderr_bytes, &[]) {
            Some(local_detail) => format!("{remote_detail} (local tar: {local_detail})"),
            None => remote_detail,
        };
        return Err(FileDropError::TransferFailed {
            host: host_display_label.to_string(),
            message: detail,
        });
    }

    let tar_status = tar_status_result.map_err(|err| FileDropError::TransferFailed {
        host: host_display_label.to_string(),
        message: format!("failed waiting on local tar: {err}"),
    })?;
    if !tar_status.success() {
        let detail = extract_output_detail(&tar_stderr_bytes, &[])
            .unwrap_or_else(|| format!("local tar exited with {tar_status}"));
        return Err(FileDropError::TransferFailed {
            host: host_display_label.to_string(),
            message: detail,
        });
    }

    Ok(String::from_utf8_lossy(&receiver_stdout_bytes).into_owned())
}

/// Validates that `drop_id` is a non-empty ASCII `[A-Za-z0-9_-]+` directory segment.
fn validate_drop_id(drop_id: &str) -> Result<(), FileDropError> {
    if drop_id.is_empty()
        || !drop_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(FileDropError::InvalidDropId(drop_id.to_string()));
    }
    Ok(())
}

/// Validates and strips trailing slashes (preserving `"/"`) from an absolute remote staging path.
fn normalize_remote_dir(dir: &str) -> Result<&str, FileDropError> {
    if !is_valid_absolute_remote_dir(dir) {
        return Err(FileDropError::InvalidPath {
            path: dir.to_string(),
            reason: "remote staging directory must be an absolute path without control characters"
                .into(),
        });
    }
    let trimmed = dir.trim_end_matches('/');
    if trimmed.is_empty() {
        Ok("/")
    } else {
        Ok(trimmed)
    }
}

/// Returns the trimmed stderr message if present, else trimmed stdout, else `None`.
fn extract_output_detail(stderr: &[u8], stdout: &[u8]) -> Option<String> {
    let err_text = String::from_utf8_lossy(stderr).trim().to_string();
    if !err_text.is_empty() {
        return Some(err_text);
    }
    let out_text = String::from_utf8_lossy(stdout).trim().to_string();
    if !out_text.is_empty() {
        return Some(out_text);
    }
    None
}
