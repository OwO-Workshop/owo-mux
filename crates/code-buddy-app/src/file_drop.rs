use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use code_buddy_core::{
    CoreError, DEFAULT_SERVER_ALIVE_COUNT_MAX, DEFAULT_SERVER_ALIVE_INTERVAL_SECS,
    DEFAULT_SSH_CONNECT_TIMEOUT_SECS, DropPathError, RemoteHostConfig, default_control_socket_path,
    format_shell_path, shell_single_quote,
};

/// Default remote temporary root preferred on Tabletop-mounted macOS workstations.
pub const DEFAULT_TABLETOP_TMP_DIR: &str = "/Volumes/Tabletop/.tmp";
/// Subdirectory under the resolved staging root holding per-drop folders.
pub const DROP_STAGING_SUBDIR: &str = "code-buddy-drops";
/// Stdout marker emitted by the remote staging script with the resolved absolute drop directory.
const REMOTE_DROP_DIR_MARKER: &str = "CB_DROP_DIR:";
/// Environment variable instructing macOS `bsdtar` to omit AppleDouble (`._*`) resource sidecars.
const COPYFILE_DISABLE_ENV_KEY: &str = "COPYFILE_DISABLE";
/// Value enabling `COPYFILE_DISABLE` for macOS `bsdtar`.
const COPYFILE_DISABLE_ENV_VALUE: &str = "1";

/// Typed errors returned while validating or staging dropped files and folders (`PROG-069`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileDropError {
    /// No paths were supplied in the drop payload.
    EmptyDrop,
    /// A local or configured staging path failed validation before any transfer ran.
    InvalidPath { path: String, reason: String },
    /// A dropped local file or directory was missing or unreadable before transfer started.
    LocalSourceUnavailable { path: String, message: String },
    /// The generated or supplied unique drop identifier contained unsafe characters.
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

impl From<FileDropError> for CoreError {
    fn from(value: FileDropError) -> Self {
        CoreError::backend("terminal file drop", value.to_string())
    }
}

/// Planned remote staging slot for one dropped local file or directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedDropEntry {
    /// Local parent directory passed to `tar -C`.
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

/// Formats the non-blocking terminal status banner displayed while remote drop transfers are in flight.
pub fn format_staging_status_banner(host_label: &str, active_count: usize) -> String {
    if active_count <= 1 {
        format!("Staging dropped file(s) to {host_label}...")
    } else {
        format!("Staging dropped file(s) to {host_label} ({active_count} active)...")
    }
}

/// Plans collision-free remote staging slots for `paths`, preserving every original basename.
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
        if raw.as_bytes().contains(&0) {
            return Err(FileDropError::InvalidPath {
                path: raw.to_string(),
                reason: "path contains a NUL byte".into(),
            });
        }
        let basename = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| FileDropError::InvalidPath {
                path: raw.to_string(),
                reason: "path must name a file or folder (cannot be filesystem root)".into(),
            })?;
        if basename.is_empty() || basename == "." || basename == ".." || basename.contains('/') {
            return Err(FileDropError::InvalidPath {
                path: raw.to_string(),
                reason: "path has an invalid basename".into(),
            });
        }
        let local_parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        };
        validated.push((local_parent, basename.to_string()));
    }

    let mut claimed_top_level: HashSet<String> = HashSet::with_capacity(validated.len());
    let mut is_duplicate = vec![false; validated.len()];
    for (idx, (_, basename)) in validated.iter().enumerate() {
        if !claimed_top_level.insert(basename.clone()) {
            is_duplicate[idx] = true;
        }
    }

    let mut next_slot: u64 = 2;
    let mut entries = Vec::with_capacity(validated.len());
    for ((local_parent, basename), duplicate) in validated.into_iter().zip(is_duplicate) {
        let slot_subdir = if duplicate {
            let mut candidate = next_slot.to_string();
            while !claimed_top_level.insert(candidate.clone()) {
                next_slot = next_slot.saturating_add(1);
                candidate = next_slot.to_string();
            }
            next_slot = next_slot.saturating_add(1);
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

/// Builds local `tar` arguments streaming every entry in `entries` to stdout, dereferencing top-level symlinks (`-H`)
/// and prefixing `./` so filenames starting with `-` are never parsed as options.
pub fn build_local_tar_args(entries: &[&StagedDropEntry]) -> Vec<OsString> {
    let mut args = Vec::with_capacity(3 + entries.len() * 3);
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

/// Builds the remote POSIX shell script that resolves the staging directory, creates `<base>/<drop_id>`,
/// extracts the incoming `tar` archive from stdin, and prints `CB_DROP_DIR:<dest>`.
pub fn build_remote_staging_script(
    drop_id: &str,
    custom_staging_dir: Option<&str>,
) -> Result<String, FileDropError> {
    validate_drop_id(drop_id)?;

    let base_assignment = match custom_staging_dir {
        Some(custom) => {
            validate_absolute_remote_dir(custom)?;
            let quoted_custom = shell_single_quote(custom);
            format!("base={quoted_custom}")
        }
        None => {
            let quoted_tabletop_tmp = shell_single_quote(DEFAULT_TABLETOP_TMP_DIR);
            let quoted_default_base =
                shell_single_quote(&format!("{DEFAULT_TABLETOP_TMP_DIR}/{DROP_STAGING_SUBDIR}"));
            format!(
                "if [ -d {quoted_tabletop_tmp} ]; then \
                   base={quoted_default_base}; \
                 else \
                   tmp_root=\"${{TMPDIR:-/tmp}}\"; \
                   tmp_root=\"${{tmp_root%/}}\"; \
                   base=\"${{tmp_root:-/}}/{DROP_STAGING_SUBDIR}\"; \
                 fi"
            )
        }
    };

    Ok(format!(
        "set -e; \
         {base_assignment}; \
         base=\"${{base%/}}\"; \
         if [ \"$base\" = \"/\" ] || [ -z \"$base\" ]; then dest=\"/{drop_id}\"; else dest=\"$base/{drop_id}\"; fi; \
         mkdir -p \"$dest\"; \
         tar -xf - -C \"$dest\"; \
         printf '{REMOTE_DROP_DIR_MARKER}%s\\n' \"$dest\""
    ))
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
    Ok(format!(
        "set -e; mkdir -p {quoted_target}; tar -xf - -C {quoted_target}"
    ))
}

/// Builds non-interactive OpenSSH arguments reusing the Host's warm `ControlPersist` socket (`ControlMaster=no`).
pub fn build_remote_staging_ssh_args(
    ssh_alias: &str,
    remote_host_config: Option<&RemoteHostConfig>,
    remote_command: &str,
) -> Vec<String> {
    let (alive_interval, alive_count) = match remote_host_config {
        Some(config) => (
            config.server_alive_interval_secs,
            config.server_alive_count_max,
        ),
        None => (
            DEFAULT_SERVER_ALIVE_INTERVAL_SECS,
            DEFAULT_SERVER_ALIVE_COUNT_MAX,
        ),
    };
    let mut args = vec![
        "-T".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        format!("ConnectTimeout={DEFAULT_SSH_CONNECT_TIMEOUT_SECS}"),
        "-o".to_string(),
        format!("ServerAliveInterval={alive_interval}"),
        "-o".to_string(),
        format!("ServerAliveCountMax={alive_count}"),
    ];

    if let Some(config) = remote_host_config {
        let control_path = default_control_socket_path(config)
            .to_string_lossy()
            .into_owned();
        let compression_value = if config.compression { "yes" } else { "no" };
        args.extend([
            "-o".to_string(),
            "ControlMaster=no".to_string(),
            "-o".to_string(),
            format!("ControlPath={control_path}"),
            "-o".to_string(),
            format!("Compression={compression_value}"),
        ]);
    }

    args.push("--".to_string());
    args.push(ssh_alias.to_string());
    args.push(remote_command.to_string());
    args
}

/// Parses the resolved absolute remote drop directory from the `CB_DROP_DIR:<path>` marker line.
pub fn parse_remote_staging_dir(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(REMOTE_DROP_DIR_MARKER))
        .map(|raw| raw.trim_end_matches('\r'))
        .filter(|path| !path.is_empty() && path.starts_with('/') && !path.as_bytes().contains(&0))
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

/// Validates local sources (`PROG-064`) and streams `tar` archives into receiver commands built by `build_receiver`.
pub fn stage_dropped_paths_with_executor<F>(
    paths: &[PathBuf],
    host_display_label: &str,
    drop_id: &str,
    custom_staging_dir: Option<&str>,
    mut build_receiver: F,
) -> Result<StagedRemoteDrop, FileDropError>
where
    F: FnMut(&str) -> Command,
{
    let entries = plan_drop_entries(paths)?;
    validate_local_sources(paths)?;

    let primary_script = build_remote_staging_script(drop_id, custom_staging_dir)?;
    let primary_batch: Vec<&StagedDropEntry> = entries
        .iter()
        .filter(|entry| entry.slot_subdir.is_none())
        .collect();
    let primary_stdout = stream_tar_batch(
        &primary_batch,
        host_display_label,
        build_receiver(&primary_script),
    )?;
    let remote_drop_dir =
        parse_remote_staging_dir(&primary_stdout).ok_or_else(|| FileDropError::TransferFailed {
            host: host_display_label.to_string(),
            message: "remote host did not report staging directory path".into(),
        })?;

    for entry in entries.iter().filter(|entry| entry.slot_subdir.is_some()) {
        if let Some(slot_subdir) = entry.slot_subdir.as_deref() {
            let sub_script = build_remote_subdir_extract_script(&remote_drop_dir, slot_subdir)?;
            let _ = stream_tar_batch(&[entry], host_display_label, build_receiver(&sub_script))?;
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

/// Checks that every dropped local file or folder exists and is readable before starting remote transfer (`PROG-064`).
fn validate_local_sources(paths: &[PathBuf]) -> Result<(), FileDropError> {
    for path in paths {
        let meta = fs::metadata(path).map_err(|err| FileDropError::LocalSourceUnavailable {
            path: path.display().to_string(),
            message: err.to_string(),
        })?;
        if meta.is_dir() {
            fs::read_dir(path).map_err(|err| FileDropError::LocalSourceUnavailable {
                path: path.display().to_string(),
                message: err.to_string(),
            })?;
        } else {
            fs::File::open(path).map_err(|err| FileDropError::LocalSourceUnavailable {
                path: path.display().to_string(),
                message: err.to_string(),
            })?;
        }
    }
    Ok(())
}

/// Pipes `tar -H -cf -` for `batch` directly into `receiver`'s stdin without deadlocking on stderr, checking both exit statuses.
fn stream_tar_batch(
    batch: &[&StagedDropEntry],
    host_display_label: &str,
    mut receiver: Command,
) -> Result<String, FileDropError> {
    let tar_args = build_local_tar_args(batch);
    let mut tar_child = Command::new("tar")
        .env(COPYFILE_DISABLE_ENV_KEY, COPYFILE_DISABLE_ENV_VALUE)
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

    let receiver_child = match receiver
        .stdin(Stdio::from(tar_stdout))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            let _ = tar_child.kill();
            let _ = tar_child.wait();
            return Err(FileDropError::TransferFailed {
                host: host_display_label.to_string(),
                message: format!("failed to spawn remote transfer command: {err}"),
            });
        }
    };

    let (receiver_result, tar_status_result, tar_stderr_bytes) = std::thread::scope(|scope| {
        let stderr_reader = scope.spawn(move || -> Vec<u8> {
            let mut buffer = Vec::new();
            if let Some(mut reader) = tar_stderr {
                let _ = reader.read_to_end(&mut buffer);
            }
            buffer
        });

        let receiver_out = receiver_child.wait_with_output();
        let tar_status = tar_child.wait();
        let stderr_bytes = stderr_reader.join().unwrap_or_default();
        (receiver_out, tar_status, stderr_bytes)
    });

    let receiver_output = receiver_result.map_err(|err| FileDropError::TransferFailed {
        host: host_display_label.to_string(),
        message: err.to_string(),
    })?;

    if !receiver_output.status.success() {
        let detail = extract_output_detail(&receiver_output.stderr, &receiver_output.stdout)
            .unwrap_or_else(|| format!("remote transfer exited with {}", receiver_output.status));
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

    Ok(String::from_utf8_lossy(&receiver_output.stdout).into_owned())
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

/// Validates an absolute remote staging root path before interpolating it into a shell command.
fn validate_absolute_remote_dir(dir: &str) -> Result<(), FileDropError> {
    if dir.trim().is_empty()
        || !dir.starts_with('/')
        || dir
            .bytes()
            .any(|byte| byte == 0 || byte == b'\n' || byte == b'\r')
    {
        return Err(FileDropError::InvalidPath {
            path: dir.to_string(),
            reason: "remote staging directory must be an absolute path without control characters"
                .into(),
        });
    }
    Ok(())
}

/// Validates and strips trailing slashes (preserving `"/"`) from a resolved remote drop directory path.
fn normalize_remote_dir(dir: &str) -> Result<&str, FileDropError> {
    validate_absolute_remote_dir(dir)?;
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
