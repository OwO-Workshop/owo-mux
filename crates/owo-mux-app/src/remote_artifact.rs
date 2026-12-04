//! Safe remote-Host Artifact SSH pull over OpenSSH `ControlPersist` sockets (`#104`).
//!
//! Enforces strict host allowlisting against configured `remote_host_configs`, POSIX single-quoting
//! via `shell_single_quote`, 32 MiB streaming transfer limits, `0o700` temp cache isolation cleaned
//! up on `Drop` and explicit quit, and loopback `ArtifactServer` serving via `ArtifactResolver`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use owo_mux_core::{
    ArtifactResolver, DiscoveredArtifact, HostId, RemoteHostConfig, ResolvedArtifact,
    build_ssh_multiplexed_command_args, is_renderable_artifact_file, normalize_home_env_prefix,
    safe_artifact_filename, shell_single_quote,
};

/// Number of bytes per MiB (`1024 * 1024`), used for transfer cap calculations and human-readable errors (`PROG-051`).
const BYTES_PER_MIB: usize = 1024 * 1024;
/// Hard transfer cap in bytes for remote SSH Artifact pulls (32 MiB bounds memory/disk and aborts huge files cleanly).
pub const MAX_REMOTE_ARTIFACT_BYTES: usize = 32 * BYTES_PER_MIB;
/// Maximum byte length accepted for a remote artifact path (4 KiB matches `MAX_ARTIFACT_TARGET_BYTES`).
pub const MAX_REMOTE_ARTIFACT_PATH_BYTES: usize = 4_096;
/// Prefix used for process-scoped `0o700` remote Artifact temporary cache directories under `std::env::temp_dir()`.
const REMOTE_ARTIFACT_CACHE_DIR_PREFIX: &str = "owo-mux-remote-artifacts";
/// Home-relative directory where `artifact.sh` stores HTML artifacts on remote Hosts.
const REMOTE_ARTIFACT_STORE_REL_DIR: &str = "context/artifacts";
/// Pointer filename maintained by `artifact.sh` for the most recently opened HTML artifact on a remote Host.
const REMOTE_ARTIFACT_LATEST_FILENAME: &str = "latest.html";
/// Fallback local filename stem when a remote path has no ASCII stem after sanitization.
const FALLBACK_LOCAL_FILENAME_STEM: &str = "artifact";
/// Streaming read chunk size in bytes when copying SSH stdout to the `0o600` cache file (64 KiB matches OS pipe buffer size so oversized transfers abort quickly).
const SSH_READ_CHUNK_BYTES: usize = 64 * 1024;
/// Buffer size in bytes per read when draining child stderr (2 KiB avoids large stack frames while draining fast).
const SSH_STDERR_READ_CHUNK_BYTES: usize = 2_048;
/// Maximum stderr bytes retained from a failing SSH process (8 KiB keeps error banners concise while preserving SSH diagnostics).
const MAX_SSH_STDERR_BYTES: usize = 8 * 1024;
/// Distinct POSIX exit code emitted by the remote fetch script when the target file does not exist (44 avoids colliding with OpenSSH 255 and shell 126/127).
const REMOTE_NOT_FOUND_EXIT_CODE: i32 = 44;
/// Sentinel marker written to remote stderr alongside exit code `44` when no matching file exists.
const REMOTE_NOT_FOUND_MARKER: &str = "OWO_MUX_REMOTE_ARTIFACT_NOT_FOUND";
/// Explicit stdout status token emitted by the batched remote existence probe when a target file exists (`PROG-051`).
const REMOTE_PROBE_EXISTS_TAG: &str = "EXISTS";
/// Explicit stdout status token emitted by the batched remote existence probe when a target file does not exist (`PROG-051`).
const REMOTE_PROBE_MISSING_TAG: &str = "MISSING";
/// Completion sentinel line emitted after every batched remote existence probe so truncated output never triggers pruning (`PROG-051`).
pub const REMOTE_PROBE_DONE_MARKER: &str = "OWO_MUX_REMOTE_ARTIFACT_PROBE_DONE";
/// Maximum stdout bytes accepted from a batched remote existence probe (64 KiB covers >128 indexed status lines while bounding memory).
const MAX_REMOTE_PROBE_STDOUT_BYTES: usize = 64 * 1024;
/// Owner-only directory permissions (`0o700`) enforced on the local remote-artifact temp cache.
const CACHE_DIR_MODE: u32 = 0o700;
/// Owner-only file permissions (`0o600`) enforced on cached remote artifact files.
const CACHE_FILE_MODE: u32 = 0o600;
/// Maximum unique-directory creation retries on `AlreadyExists` before failing (64 handles concurrent PID/counter collisions without looping forever).
const MAX_CACHE_CREATE_ATTEMPTS: usize = 64;

/// Process-wide monotonic counter isolating multiple `RemoteArtifactCache` instances (including parallel tests).
static NEXT_CACHE_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

/// Typed domain errors returned by the remote SSH Artifact puller (`PROG-069`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteArtifactError {
    /// Requested host is not present in `remote_host_configs`; `ssh` is never spawned.
    UnconfiguredHost { host: String },
    /// Remote path is empty, relative, contains control characters, or lacks a renderable extension.
    InvalidRemotePath { path: String, reason: String },
    /// Failed creating, securing, or writing inside the local `0o700` temp cache.
    CacheIo { context: String, message: String },
    /// Failed spawning or waiting on the local `ssh` child process.
    SshSpawn { host: String, message: String },
    /// Remote file (or `artifact.sh` named + `latest.html` fallback) was not found on the remote Host.
    RemoteNotFound { host: String, target: String },
    /// Remote `ssh` transfer exited with a non-zero status other than not-found.
    SshFailed { host: String, stderr: String },
    /// Remote artifact exceeded the 32 MiB transfer cap and was aborted cleanly.
    TransferLimitExceeded { host: String, limit_bytes: usize },
    /// Remote transfer produced an empty file or failed local `ArtifactResolver` validation.
    InvalidFetchedArtifact { message: String },
}

impl fmt::Display for RemoteArtifactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnconfiguredHost { host } => write!(
                f,
                "Remote host '{host}' is not configured in mux.toml; refusing to run ssh."
            ),
            Self::InvalidRemotePath { path, reason } => {
                write!(f, "Invalid remote artifact path '{path}': {reason}.")
            }
            Self::CacheIo { context, message } => {
                write!(f, "Remote artifact cache error ({context}): {message}.")
            }
            Self::SshSpawn { host, message } => {
                write!(f, "Failed to run ssh for remote host '{host}': {message}.")
            }
            Self::RemoteNotFound { host, target } => {
                write!(f, "Remote artifact not found on '{host}' ({target}).")
            }
            Self::SshFailed { host, stderr } => {
                if stderr.is_empty() {
                    write!(f, "SSH fetch from '{host}' failed.")
                } else {
                    write!(f, "SSH fetch from '{host}' failed: {stderr}")
                }
            }
            Self::TransferLimitExceeded { host, limit_bytes } => {
                let limit_mib = limit_bytes / BYTES_PER_MIB;
                if limit_mib > 0 && limit_bytes.is_multiple_of(BYTES_PER_MIB) {
                    write!(
                        f,
                        "Remote artifact from '{host}' exceeded the {limit_mib} MiB transfer limit."
                    )
                } else {
                    write!(
                        f,
                        "Remote artifact from '{host}' exceeded the {limit_bytes}-byte transfer limit."
                    )
                }
            }
            Self::InvalidFetchedArtifact { message } => {
                write!(f, "Fetched remote artifact could not be opened: {message}.")
            }
        }
    }
}

impl std::error::Error for RemoteArtifactError {}

/// Remote artifact pull request targeting either an `artifact.sh` pull block or a concrete renderable file path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RemoteArtifactRequest {
    /// `artifact pull <host>` block with optional title from `📄 Artifact - <title>`.
    ArtifactPull { host: String, title: Option<String> },
    /// Concrete remote renderable file path (`.html`, `.htm`, `.svg`, image, or `.pdf`).
    RemoteFile { host: String, remote_path: String },
}

impl RemoteArtifactRequest {
    /// Returns the requested remote host identifier or alias before allowlist resolution.
    pub fn requested_host(&self) -> &str {
        match self {
            Self::ArtifactPull { host, .. } | Self::RemoteFile { host, .. } => host.as_str(),
        }
    }

    /// Returns a clone of this request targeting `resolved_host` after allowlist/fallback resolution.
    fn with_host(&self, resolved_host: impl Into<String>) -> Self {
        let host = resolved_host.into();
        match self {
            Self::ArtifactPull { title, .. } => Self::ArtifactPull {
                host,
                title: title.clone(),
            },
            Self::RemoteFile { remote_path, .. } => Self::RemoteFile {
                host,
                remote_path: remote_path.clone(),
            },
        }
    }
}

/// Validated remote POSIX shell command and local cache filename planned before spawning `ssh` (`PROG-064`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFetchCommandPlan {
    /// Single-line POSIX shell command executed over SSH to stream the artifact bytes to stdout.
    pub remote_command: String,
    /// Sanitized local filename preserving the validated renderable extension for `ArtifactResolver`.
    pub local_filename: String,
    /// Concise human-readable remote target description for UI banners and errors.
    pub display_target: String,
}

/// Successful remote artifact fetch staged in the `0o700` local temp cache and validated by `ArtifactResolver`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedRemoteArtifact {
    /// Per-fetch subdirectory inside `RemoteArtifactCache` owning `local_path`.
    pub fetch_dir: PathBuf,
    /// Local `0o600` cached file path ready to mount on loopback `ArtifactServer`.
    pub local_path: PathBuf,
    /// Canonical `ResolvedArtifact` validated by `ArtifactResolver` (never a raw `file://` URL).
    pub resolved_artifact: ResolvedArtifact,
    /// Human-readable remote origin label (for example `devbox:~/context/artifacts/q4-audit.html`).
    pub display_target: String,
    /// Exact byte count transferred over SSH.
    pub bytes_fetched: usize,
}

/// Process-scoped `0o700` temporary cache directory for SSH-pulled remote Artifacts, deleted on `Drop` and `cleanup()`.
#[derive(Debug)]
pub struct RemoteArtifactCache {
    /// Absolute path of the freshly created `0o700` cache root directory.
    root_dir: PathBuf,
    /// Monotonic counter isolating per-fetch subdirectories inside `root_dir`.
    next_fetch_id: AtomicU64,
}

impl RemoteArtifactCache {
    /// Creates a fresh owner-only (`0o700`) temporary cache directory under `std::env::temp_dir()`.
    ///
    /// Returns `RemoteArtifactError::CacheIo` if directory creation or `chmod 0700` fails.
    pub fn new() -> Result<Self, RemoteArtifactError> {
        Self::new_in(&std::env::temp_dir())
    }

    /// Creates a fresh owner-only (`0o700`) temporary cache directory beneath `base_dir`, removing partial dirs on permission error.
    fn new_in(base_dir: &Path) -> Result<Self, RemoteArtifactError> {
        for _ in 0..MAX_CACHE_CREATE_ATTEMPTS {
            let instance_id = NEXT_CACHE_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
            let candidate = base_dir.join(format!(
                "{REMOTE_ARTIFACT_CACHE_DIR_PREFIX}-{}-{instance_id}",
                std::process::id()
            ));
            match DirBuilder::new().mode(CACHE_DIR_MODE).create(&candidate) {
                Ok(()) => {
                    if let Err(err) =
                        fs::set_permissions(&candidate, fs::Permissions::from_mode(CACHE_DIR_MODE))
                    {
                        remove_dir_logging_error(&candidate);
                        return Err(RemoteArtifactError::CacheIo {
                            context: format!("chmod 0700 {}", candidate.display()),
                            message: err.to_string(),
                        });
                    }
                    return Ok(Self {
                        root_dir: candidate,
                        next_fetch_id: AtomicU64::new(1),
                    });
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(RemoteArtifactError::CacheIo {
                        context: format!("create cache dir {}", candidate.display()),
                        message: err.to_string(),
                    });
                }
            }
        }

        Err(RemoteArtifactError::CacheIo {
            context: format!("allocate cache dir in {}", base_dir.display()),
            message: "exceeded unique directory creation attempts".into(),
        })
    }

    /// Returns the absolute path of this `0o700` temporary cache root directory.
    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// Immediately deletes the `0o700` cache root directory on disk, safe to call before `[NSApp terminate:]` even while `Arc` clones exist.
    pub fn cleanup(&self) {
        remove_dir_logging_error(&self.root_dir);
    }

    /// Allocates a fresh owner-only (`0o700`) per-fetch subdirectory inside this cache, removing it if `chmod` fails.
    fn allocate_fetch_dir(&self) -> Result<PathBuf, RemoteArtifactError> {
        let fetch_id = self.next_fetch_id.fetch_add(1, Ordering::Relaxed);
        let dir = self.root_dir.join(format!("fetch-{fetch_id}"));
        DirBuilder::new()
            .mode(CACHE_DIR_MODE)
            .create(&dir)
            .map_err(|err| RemoteArtifactError::CacheIo {
                context: format!("create fetch dir {}", dir.display()),
                message: err.to_string(),
            })?;
        if let Err(err) = fs::set_permissions(&dir, fs::Permissions::from_mode(CACHE_DIR_MODE)) {
            remove_dir_logging_error(&dir);
            return Err(RemoteArtifactError::CacheIo {
                context: format!("chmod 0700 {}", dir.display()),
                message: err.to_string(),
            });
        }
        Ok(dir)
    }

    /// Removes one previously allocated per-fetch subdirectory when superseded, failed, or closed.
    pub fn remove_fetch_dir(&self, fetch_dir: &Path) {
        if !fetch_dir.starts_with(&self.root_dir) || fetch_dir == self.root_dir {
            return;
        }
        remove_dir_logging_error(fetch_dir);
    }
}

impl Drop for RemoteArtifactCache {
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// RAII cleanup guard removing an in-progress `fetch-<id>` subdirectory on any early error return.
struct FetchDirGuard<'a> {
    /// Owning remote artifact cache performing bounded path-checked removal.
    cache: &'a RemoteArtifactCache,
    /// Per-fetch subdirectory path, taken via `disarm()` once fetch validation succeeds.
    dir: Option<PathBuf>,
}

impl<'a> FetchDirGuard<'a> {
    /// Wraps `dir` so dropping this guard deletes `dir` unless `disarm()` transfers ownership to the caller.
    fn new(cache: &'a RemoteArtifactCache, dir: PathBuf) -> Self {
        Self {
            cache,
            dir: Some(dir),
        }
    }

    /// Releases ownership of `dir` after a fetch completes and passes validation.
    fn disarm(mut self) -> PathBuf {
        self.dir.take().unwrap_or_default()
    }
}

impl Drop for FetchDirGuard<'_> {
    fn drop(&mut self) {
        if let Some(dir) = self.dir.take() {
            self.cache.remove_fetch_dir(&dir);
        }
    }
}

/// Tracks monotonic remote-artifact fetch generations to suppress stale async completions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteArtifactFetchTracker {
    /// Monotonic generation counter bumped on every fetch start, local open, or panel close.
    generation: u64,
    /// Human-readable loading banner for the active in-flight remote fetch, if any.
    in_flight_label: Option<String>,
}

impl RemoteArtifactFetchTracker {
    /// Creates an idle fetch tracker with no in-flight remote transfer.
    pub const fn new() -> Self {
        Self {
            generation: 0,
            in_flight_label: None,
        }
    }

    /// Starts a new remote fetch generation, replacing any prior in-flight label, and returns its generation ID.
    ///
    /// Saturates at `u64::MAX` on purpose because `u64` headroom exceeds any app lifetime (`PROG-072`).
    pub fn begin_fetch(&mut self, label: impl Into<String>) -> u64 {
        self.generation = self.generation.saturating_add(1);
        self.in_flight_label = Some(label.into());
        self.generation
    }

    /// Invalidates any in-flight remote fetch (called when opening a local artifact or closing the panel).
    ///
    /// Saturates at `u64::MAX` on purpose because `u64` headroom exceeds any app lifetime (`PROG-072`).
    pub fn invalidate(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.in_flight_label = None;
    }

    /// Marks `generation` complete, clearing the loading banner and returning `true` only when it matches the active generation.
    pub fn finish_if_current(&mut self, generation: u64) -> bool {
        if self.generation != generation {
            return false;
        }
        self.in_flight_label = None;
        true
    }

    /// Returns the non-blocking loading banner for the currently active remote fetch, if any.
    pub fn in_flight_label(&self) -> Option<&str> {
        self.in_flight_label.as_deref()
    }
}

/// Resolves `requested_host` strictly against configured `remote_host_configs`, rejecting untrusted hosts (`PROG-064`).
///
/// Matches exact `HostId`, exact `ssh_alias`, then ASCII case-insensitive `HostId`/`ssh_alias` in
/// deterministic `HostId` order. Returns `RemoteArtifactError::UnconfiguredHost` if no configured
/// host matches; callers MUST invoke `ssh` using the returned `RemoteHostConfig::ssh_alias`.
pub fn resolve_allowlisted_remote_host<'a>(
    requested_host: &str,
    remote_host_configs: &'a HashMap<HostId, RemoteHostConfig>,
) -> Result<&'a RemoteHostConfig, RemoteArtifactError> {
    let trimmed = requested_host.trim();
    if trimmed.is_empty() {
        return Err(RemoteArtifactError::UnconfiguredHost {
            host: requested_host.to_string(),
        });
    }
    if let Some(exact_id) = remote_host_configs.get(&HostId::new(trimmed)) {
        return Ok(exact_id);
    }

    let mut ordered_configs: Vec<&RemoteHostConfig> = remote_host_configs.values().collect();
    ordered_configs.sort_by(|left, right| left.id.as_str().cmp(right.id.as_str()));

    if let Some(exact_alias) = ordered_configs
        .iter()
        .copied()
        .find(|cfg| cfg.ssh_alias == trimmed)
    {
        return Ok(exact_alias);
    }

    if let Some(case_insensitive) = ordered_configs.iter().copied().find(|cfg| {
        cfg.id.as_str().eq_ignore_ascii_case(trimmed) || cfg.ssh_alias.eq_ignore_ascii_case(trimmed)
    }) {
        return Ok(case_insensitive);
    }

    Err(RemoteArtifactError::UnconfiguredHost {
        host: requested_host.to_string(),
    })
}

/// Resolves `requested_host` against `remote_host_configs`, falling back to an originating remote Session's
/// `fallback_host` when `requested_host` is a non-empty, non-flag alias absent from `config.toml` (`#169`, `PROG-064`).
///
/// Always prefers an explicitly allowlisted `requested_host`, and preserves `requested_host` in
/// `RemoteArtifactError::UnconfiguredHost` when neither host is configured.
fn resolve_allowlisted_remote_host_with_fallback<'a>(
    requested_host: &str,
    fallback_host: Option<&str>,
    remote_host_configs: &'a HashMap<HostId, RemoteHostConfig>,
) -> Result<&'a RemoteHostConfig, RemoteArtifactError> {
    let trimmed = requested_host.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return Err(RemoteArtifactError::UnconfiguredHost {
            host: requested_host.to_string(),
        });
    }
    match resolve_allowlisted_remote_host(trimmed, remote_host_configs) {
        Ok(cfg) => Ok(cfg),
        Err(original_err) => {
            if let Some(fallback) = fallback_host
                && let Ok(fallback_cfg) =
                    resolve_allowlisted_remote_host(fallback, remote_host_configs)
            {
                return Ok(fallback_cfg);
            }
            Err(original_err)
        }
    }
}

/// Resolves `request`'s target host (with optional originating Session fallback) and returns the allowlisted
/// `RemoteHostConfig` alongside a normalized `RemoteArtifactRequest` targeting `host_config.id` (`#169`, `PROG-064`).
pub fn resolve_remote_artifact_request<'a>(
    request: &RemoteArtifactRequest,
    fallback_host: Option<&str>,
    remote_host_configs: &'a HashMap<HostId, RemoteHostConfig>,
) -> Result<(&'a RemoteHostConfig, RemoteArtifactRequest), RemoteArtifactError> {
    let host_config = resolve_allowlisted_remote_host_with_fallback(
        request.requested_host(),
        fallback_host,
        remote_host_configs,
    )?;
    let normalized = request.with_host(host_config.id.as_str());
    Ok((host_config, normalized))
}

/// Returns the home-relative `artifact.sh` store filename and relative path for an optional explicit title (`RULE-027`).
fn remote_artifact_pull_rel_path(title: Option<&str>) -> (String, String) {
    let trimmed_title = title.map(str::trim).filter(|val| !val.is_empty());
    let filename = match trimmed_title {
        Some(explicit_title) => format!("{}.html", safe_artifact_filename(explicit_title)),
        None => REMOTE_ARTIFACT_LATEST_FILENAME.to_string(),
    };
    let rel_path = format!("{REMOTE_ARTIFACT_STORE_REL_DIR}/{filename}");
    (filename, rel_path)
}

/// Returns the home-prefixed remote `artifact.sh` store path (`~/context/artifacts/<stem>.html` or `latest.html`) (`RULE-027`).
pub fn remote_artifact_pull_display_path(title: Option<&str>) -> String {
    let (_, rel_path) = remote_artifact_pull_rel_path(title);
    format!("~/{rel_path}")
}

/// Explicit existence outcome reported for one target in a batched remote SSH artifact probe (`#284`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteArtifactExistence {
    /// Remote shell explicitly confirmed the target artifact file exists (`-f`).
    Exists,
    /// Remote shell explicitly confirmed the target artifact file does not exist.
    Missing,
}

/// Validated POSIX shell target expression(s) shared by remote fetch and batched existence probes (`RULE-027`).
enum PlannedRemoteTarget {
    /// Single remote file expression (`RemoteFile` or untitled `ArtifactPull`).
    Single {
        expr: String,
        local_filename: String,
        display_target: String,
    },
    /// Primary named `artifact.sh` path with `latest.html` fallback (`ArtifactPull` with explicit title).
    PrimaryWithFallback {
        primary_expr: String,
        fallback_expr: String,
        local_filename: String,
        display_target: String,
    },
}

/// Validates `request` and computes the shared POSIX shell path expression(s) used by fetch and existence probes (`PROG-064`, `RULE-027`).
fn plan_remote_target(
    request: &RemoteArtifactRequest,
) -> Result<PlannedRemoteTarget, RemoteArtifactError> {
    match request {
        RemoteArtifactRequest::ArtifactPull { host, title } => {
            let trimmed_host = host.trim();
            let trimmed_title = title
                .as_deref()
                .map(str::trim)
                .filter(|val| !val.is_empty());
            let (fallback_filename, fallback_rel) = remote_artifact_pull_rel_path(None);
            let fallback_expr = format!("\"$HOME\"/{}", shell_single_quote(&fallback_rel));

            match trimmed_title {
                Some(explicit_title) => {
                    let (primary_filename, primary_rel) =
                        remote_artifact_pull_rel_path(Some(explicit_title));
                    let primary_expr = format!("\"$HOME\"/{}", shell_single_quote(&primary_rel));
                    Ok(PlannedRemoteTarget::PrimaryWithFallback {
                        primary_expr,
                        fallback_expr,
                        local_filename: primary_filename,
                        display_target: format!("{trimmed_host}:~/{primary_rel}"),
                    })
                }
                None => Ok(PlannedRemoteTarget::Single {
                    expr: fallback_expr,
                    local_filename: fallback_filename,
                    display_target: format!("{trimmed_host}:~/{fallback_rel}"),
                }),
            }
        }
        RemoteArtifactRequest::RemoteFile { host, remote_path } => {
            let trimmed_host = host.trim();
            let validated_path = validate_remote_artifact_path(remote_path)?;
            let local_filename = sanitize_local_cache_filename(validated_path.as_ref())?;
            let expr = if let Some(home_suffix) = validated_path.strip_prefix("~/") {
                format!("\"$HOME\"/{}", shell_single_quote(home_suffix))
            } else {
                shell_single_quote(validated_path.as_ref())
            };
            Ok(PlannedRemoteTarget::Single {
                expr,
                local_filename,
                display_target: format!("{trimmed_host}:{validated_path}"),
            })
        }
    }
}

/// Validates `request` and plans the POSIX remote fetch command and local filename before spawning `ssh` (`PROG-064`, `RULE-027`).
///
/// Returns `RemoteArtifactError::InvalidRemotePath` if a `RemoteFile` path is empty, oversized,
/// relative, trailing-slash, contains control characters, or lacks a renderable extension.
pub fn build_remote_artifact_fetch_command(
    request: &RemoteArtifactRequest,
) -> Result<RemoteFetchCommandPlan, RemoteArtifactError> {
    match plan_remote_target(request)? {
        PlannedRemoteTarget::PrimaryWithFallback {
            primary_expr,
            fallback_expr,
            local_filename,
            display_target,
        } => {
            let remote_command = format!(
                "p={primary_expr}; f={fallback_expr}; \
                 if [ -f \"$p\" ]; then exec cat -- \"$p\"; \
                 elif [ -f \"$f\" ]; then exec cat -- \"$f\"; \
                 else printf '%s\\n' '{REMOTE_NOT_FOUND_MARKER}' >&2; exit {REMOTE_NOT_FOUND_EXIT_CODE}; fi"
            );
            Ok(RemoteFetchCommandPlan {
                remote_command,
                local_filename,
                display_target,
            })
        }
        PlannedRemoteTarget::Single {
            expr,
            local_filename,
            display_target,
        } => {
            let remote_command = format!(
                "target={expr}; \
                 if [ -f \"$target\" ]; then exec cat -- \"$target\"; \
                 else printf '%s\\n' '{REMOTE_NOT_FOUND_MARKER}' >&2; exit {REMOTE_NOT_FOUND_EXIT_CODE}; fi"
            );
            Ok(RemoteFetchCommandPlan {
                remote_command,
                local_filename,
                display_target,
            })
        }
    }
}

/// Plans one batched POSIX shell existence probe for `requests`, emitting `<index>\tEXISTS` or `<index>\tMISSING` plus `REMOTE_PROBE_DONE_MARKER` (`PROG-064`, `RULE-027`).
pub fn build_remote_artifact_existence_probe_command(
    requests: &[RemoteArtifactRequest],
) -> Result<String, RemoteArtifactError> {
    let mut parts = Vec::with_capacity(requests.len().saturating_add(1));
    for (index, request) in requests.iter().enumerate() {
        let check = match plan_remote_target(request)? {
            PlannedRemoteTarget::Single { expr, .. } => format!(
                "if [ -f {expr} ]; then printf '%d\\t{REMOTE_PROBE_EXISTS_TAG}\\n' {index}; \
                 else printf '%d\\t{REMOTE_PROBE_MISSING_TAG}\\n' {index}; fi"
            ),
            PlannedRemoteTarget::PrimaryWithFallback {
                primary_expr,
                fallback_expr,
                ..
            } => format!(
                "if [ -f {primary_expr} ] || [ -f {fallback_expr} ]; then \
                 printf '%d\\t{REMOTE_PROBE_EXISTS_TAG}\\n' {index}; \
                 else printf '%d\\t{REMOTE_PROBE_MISSING_TAG}\\n' {index}; fi"
            ),
        };
        parts.push(check);
    }
    parts.push(format!("printf '%s\\n' '{REMOTE_PROBE_DONE_MARKER}'"));
    Ok(parts.join("; "))
}

/// Parses batched remote existence probe stdout, returning `None` for any unconfirmed, ambiguous, or truncated target so failures never prune (`RULE-025`, `#284`).
pub fn parse_remote_artifact_existence_probe_output(
    stdout: &str,
    expected_count: usize,
) -> Vec<Option<RemoteArtifactExistence>> {
    if expected_count == 0 {
        return Vec::new();
    }
    let mut results: Vec<Option<RemoteArtifactExistence>> = vec![None; expected_count];
    let mut conflicted: Vec<bool> = vec![false; expected_count];
    let mut saw_done_marker = false;

    for raw_line in stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line == REMOTE_PROBE_DONE_MARKER {
            saw_done_marker = true;
            break;
        }
        let Some((idx_str, tag)) = line.split_once('\t') else {
            continue;
        };
        if idx_str.is_empty() || !idx_str.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let Ok(index) = idx_str.parse::<usize>() else {
            continue;
        };
        if index >= expected_count {
            continue;
        }
        let status = match tag {
            REMOTE_PROBE_EXISTS_TAG => RemoteArtifactExistence::Exists,
            REMOTE_PROBE_MISSING_TAG => RemoteArtifactExistence::Missing,
            _ => continue,
        };
        if conflicted[index] {
            continue;
        }
        match results[index] {
            None => results[index] = Some(status),
            Some(prev) if prev == status => {}
            Some(_) => {
                conflicted[index] = true;
                results[index] = None;
            }
        }
    }

    if !saw_done_marker {
        return vec![None; expected_count];
    }
    results
}

/// Runs one batched SSH existence probe over `host`'s warm `ControlPersist` socket, returning `Err` on transport failure so callers never prune on SSH errors (`#284`).
pub fn probe_remote_artifacts_existence(
    host: &str,
    requests: &[RemoteArtifactRequest],
    remote_host_configs: &HashMap<HostId, RemoteHostConfig>,
) -> Result<Vec<Option<RemoteArtifactExistence>>, RemoteArtifactError> {
    probe_remote_artifacts_existence_with_executor(
        host,
        requests,
        remote_host_configs,
        |_config, ssh_args| {
            let mut cmd = Command::new("ssh");
            cmd.args(ssh_args);
            cmd
        },
    )
}

/// Validates allowlist and paths (`PROG-064`), executes one batched probe via `build_command`, and parses explicit `EXISTS`/`MISSING` statuses without pruning on errors (`#284`).
pub fn probe_remote_artifacts_existence_with_executor<F>(
    host: &str,
    requests: &[RemoteArtifactRequest],
    remote_host_configs: &HashMap<HostId, RemoteHostConfig>,
    build_command: F,
) -> Result<Vec<Option<RemoteArtifactExistence>>, RemoteArtifactError>
where
    F: FnOnce(&RemoteHostConfig, &[String]) -> Command,
{
    let host_config = resolve_allowlisted_remote_host(host, remote_host_configs)?;
    if requests.is_empty() {
        return Ok(Vec::new());
    }
    let remote_command = build_remote_artifact_existence_probe_command(requests)?;
    let ssh_args = build_remote_artifact_ssh_args(host_config, &remote_command);
    let host_name = host_config.id.as_str().to_string();

    let mut command = build_command(host_config, &ssh_args);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command
        .spawn()
        .map_err(|err| RemoteArtifactError::SshSpawn {
            host: host_name.clone(),
            message: err.to_string(),
        })?;

    let Some(stdout) = child.stdout.take() else {
        terminate_child(&mut child);
        return Err(RemoteArtifactError::SshSpawn {
            host: host_name,
            message: "missing piped stdout handle".into(),
        });
    };
    let Some(stderr) = child.stderr.take() else {
        terminate_child(&mut child);
        return Err(RemoteArtifactError::SshSpawn {
            host: host_name,
            message: "missing piped stderr handle".into(),
        });
    };

    let ((stdout_bytes, stdout_truncated), stderr_bytes) = std::thread::scope(|scope| {
        let stderr_handle = scope.spawn(move || read_bounded_stderr(stderr, MAX_SSH_STDERR_BYTES));
        let stdout_outcome = read_bounded_pipe(stdout, MAX_REMOTE_PROBE_STDOUT_BYTES);
        let collected_stderr = match stderr_handle.join() {
            Ok(bytes) => bytes,
            Err(_) => {
                eprintln!("owo-mux remote artifact probe stderr reader thread panicked");
                Vec::new()
            }
        };
        (stdout_outcome, collected_stderr)
    });

    let status = child.wait().map_err(|err| RemoteArtifactError::SshSpawn {
        host: host_name.clone(),
        message: err.to_string(),
    })?;

    if !status.success() {
        let stderr_text = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
        return Err(RemoteArtifactError::SshFailed {
            host: host_name,
            stderr: stderr_text,
        });
    }

    if stdout_truncated {
        return Err(RemoteArtifactError::SshFailed {
            host: host_name,
            stderr: "remote existence probe output exceeded byte limit".into(),
        });
    }

    let stdout_text = String::from_utf8_lossy(&stdout_bytes);
    Ok(parse_remote_artifact_existence_probe_output(
        &stdout_text,
        requests.len(),
    ))
}

/// Builds non-interactive OpenSSH arguments reusing `config`'s warm `ControlPersist` socket (`RULE-027`).
pub fn build_remote_artifact_ssh_args(
    config: &RemoteHostConfig,
    remote_command: &str,
) -> Vec<String> {
    build_ssh_multiplexed_command_args(&config.ssh_alias, Some(config), remote_command)
}

/// Fetches a remote artifact over the allowlisted Host's warm OpenSSH `ControlPersist` socket (`#104`).
///
/// Returns typed `RemoteArtifactError` variants on unconfigured hosts, invalid paths, cache I/O
/// errors, SSH spawn/exit failures, missing remote files, >32 MiB transfers, or invalid artifacts.
pub fn fetch_remote_artifact(
    request: &RemoteArtifactRequest,
    remote_host_configs: &HashMap<HostId, RemoteHostConfig>,
    cache: &RemoteArtifactCache,
) -> Result<FetchedRemoteArtifact, RemoteArtifactError> {
    fetch_remote_artifact_with_executor(
        request,
        remote_host_configs,
        cache,
        MAX_REMOTE_ARTIFACT_BYTES,
        |_config, ssh_args| {
            let mut cmd = Command::new("ssh");
            cmd.args(ssh_args);
            cmd
        },
    )
}

/// Returns the cached `FetchedRemoteArtifact` for `request` when its local file still exists on disk (`RULE-027`).
pub fn lookup_cached_remote_artifact<'a>(
    cache: &'a HashMap<RemoteArtifactRequest, FetchedRemoteArtifact>,
    request: &RemoteArtifactRequest,
) -> Option<&'a FetchedRemoteArtifact> {
    cache
        .get(request)
        .filter(|fetched| fetched.local_path.is_file())
}

/// Validates allowlist and path (`PROG-064`), streams up to `max_bytes` from `build_command`, caches in `0o600`, and resolves via `ArtifactResolver`.
///
/// Cleans up its `fetch-<id>` cache subdirectory via `FetchDirGuard` on every failure path and
/// returns typed `RemoteArtifactError` variants without leaving partial files or hung children.
pub fn fetch_remote_artifact_with_executor<F>(
    request: &RemoteArtifactRequest,
    remote_host_configs: &HashMap<HostId, RemoteHostConfig>,
    cache: &RemoteArtifactCache,
    max_bytes: usize,
    build_command: F,
) -> Result<FetchedRemoteArtifact, RemoteArtifactError>
where
    F: FnOnce(&RemoteHostConfig, &[String]) -> Command,
{
    let host_config =
        resolve_allowlisted_remote_host(request.requested_host(), remote_host_configs)?;
    let plan = build_remote_artifact_fetch_command(request)?;
    let ssh_args = build_remote_artifact_ssh_args(host_config, &plan.remote_command);
    let host_name = host_config.id.as_str().to_string();

    let fetch_dir = cache.allocate_fetch_dir()?;
    let local_path = fetch_dir.join(&plan.local_filename);
    let fetch_guard = FetchDirGuard::new(cache, fetch_dir);

    let mut output_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(CACHE_FILE_MODE)
        .open(&local_path)
        .map_err(|err| RemoteArtifactError::CacheIo {
            context: format!("create cached file {}", local_path.display()),
            message: err.to_string(),
        })?;
    fs::set_permissions(&local_path, fs::Permissions::from_mode(CACHE_FILE_MODE)).map_err(
        |err| RemoteArtifactError::CacheIo {
            context: format!("chmod 0600 {}", local_path.display()),
            message: err.to_string(),
        },
    )?;

    let mut command = build_command(host_config, &ssh_args);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command
        .spawn()
        .map_err(|err| RemoteArtifactError::SshSpawn {
            host: host_name.clone(),
            message: err.to_string(),
        })?;

    let Some(mut stdout) = child.stdout.take() else {
        terminate_child(&mut child);
        return Err(RemoteArtifactError::SshSpawn {
            host: host_name,
            message: "missing piped stdout handle".into(),
        });
    };
    let Some(stderr) = child.stderr.take() else {
        terminate_child(&mut child);
        return Err(RemoteArtifactError::SshSpawn {
            host: host_name,
            message: "missing piped stderr handle".into(),
        });
    };

    let (stream_result, stderr_bytes) = std::thread::scope(|scope| {
        let stderr_handle = scope.spawn(move || read_bounded_stderr(stderr, MAX_SSH_STDERR_BYTES));
        let copy_result = copy_bounded_stream(&mut stdout, &mut output_file, max_bytes, &host_name);
        drop(stdout);
        if copy_result.is_err() {
            terminate_child(&mut child);
        }
        let collected_stderr = match stderr_handle.join() {
            Ok(bytes) => bytes,
            Err(_) => {
                eprintln!("owo-mux remote artifact stderr reader thread panicked");
                Vec::new()
            }
        };
        (copy_result, collected_stderr)
    });

    let bytes_fetched = stream_result?;
    output_file
        .flush()
        .map_err(|err| RemoteArtifactError::CacheIo {
            context: format!("flush {}", local_path.display()),
            message: err.to_string(),
        })?;
    drop(output_file);

    let status = child.wait().map_err(|err| RemoteArtifactError::SshSpawn {
        host: host_name.clone(),
        message: err.to_string(),
    })?;

    if !status.success() {
        let stderr_text = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
        if status.code() == Some(REMOTE_NOT_FOUND_EXIT_CODE)
            || stderr_text.contains(REMOTE_NOT_FOUND_MARKER)
        {
            return Err(RemoteArtifactError::RemoteNotFound {
                host: host_name,
                target: plan.display_target,
            });
        }
        return Err(RemoteArtifactError::SshFailed {
            host: host_name,
            stderr: stderr_text,
        });
    }

    if bytes_fetched == 0 {
        return Err(RemoteArtifactError::InvalidFetchedArtifact {
            message: format!("remote artifact '{}' is empty", plan.display_target),
        });
    }

    let resolved_artifact = ArtifactResolver::resolve_user_input(&local_path.to_string_lossy())
        .map_err(|err| RemoteArtifactError::InvalidFetchedArtifact {
            message: err.to_string(),
        })?;

    Ok(FetchedRemoteArtifact {
        fetch_dir: fetch_guard.disarm(),
        local_path,
        resolved_artifact,
        display_target: plan.display_target,
        bytes_fetched,
    })
}

/// Selects the newest newly-discovered `📄 Artifact - <title>` block eligible for `Auto-open`, advancing `last_seen_seq_watermark`.
///
/// Advances `last_seen_seq_watermark` whenever `latest_global_seq` advances even while disabled or hidden
/// so enabling `Auto-open` or switching back to the Artifacts tab never retroactively opens stale blocks.
pub fn select_auto_open_candidate<'a>(
    auto_open_enabled: bool,
    artifacts_tab_visible: bool,
    last_seen_seq_watermark: &mut u64,
    latest_global_seq: u64,
    scoped_artifacts: &'a [DiscoveredArtifact],
) -> Option<&'a DiscoveredArtifact> {
    let previous_watermark = *last_seen_seq_watermark;
    if latest_global_seq <= previous_watermark {
        return None;
    }
    *last_seen_seq_watermark = latest_global_seq;
    if !auto_open_enabled || !artifacts_tab_visible {
        return None;
    }
    scoped_artifacts
        .iter()
        .filter(|item| item.last_seen_seq > previous_watermark && item.is_explicit_artifact_block())
        .max_by_key(|item| item.last_seen_seq)
}

/// Validates that `raw_path` is an absolute (`/`), home-relative (`~/`), or `$HOME/`/`${HOME}/` non-directory path with a renderable extension and no control bytes.
fn validate_remote_artifact_path(raw_path: &str) -> Result<Cow<'_, str>, RemoteArtifactError> {
    let normalized = normalize_home_env_prefix(raw_path.trim());
    let trimmed = normalized.as_ref();
    if trimmed.is_empty() {
        return Err(RemoteArtifactError::InvalidRemotePath {
            path: raw_path.to_string(),
            reason: "path is empty".into(),
        });
    }
    if trimmed.len() > MAX_REMOTE_ARTIFACT_PATH_BYTES {
        return Err(RemoteArtifactError::InvalidRemotePath {
            path: trimmed.to_string(),
            reason: format!("path exceeds {MAX_REMOTE_ARTIFACT_PATH_BYTES} bytes"),
        });
    }
    if trimmed.ends_with('/') {
        return Err(RemoteArtifactError::InvalidRemotePath {
            path: trimmed.to_string(),
            reason: "path must name a file, not a directory".into(),
        });
    }
    if trimmed.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(RemoteArtifactError::InvalidRemotePath {
            path: trimmed.to_string(),
            reason: "path contains control characters".into(),
        });
    }
    if trimmed.starts_with('~') {
        if !trimmed.starts_with("~/") || trimmed.starts_with("~//") {
            return Err(RemoteArtifactError::InvalidRemotePath {
                path: trimmed.to_string(),
                reason: "tilde paths must start with '~/' without leading double slash".into(),
            });
        }
    } else if !trimmed.starts_with('/') {
        return Err(RemoteArtifactError::InvalidRemotePath {
            path: trimmed.to_string(),
            reason: "path must be absolute ('/') or home-relative ('~/')".into(),
        });
    }
    if !is_renderable_artifact_file(Path::new(trimmed)) {
        return Err(RemoteArtifactError::InvalidRemotePath {
            path: trimmed.to_string(),
            reason: "file extension is not a renderable artifact format".into(),
        });
    }
    Ok(normalized)
}

/// Derives a safe local cache filename by reusing `safe_artifact_filename` (`RULE-027`) with the validated lowercase extension.
fn sanitize_local_cache_filename(remote_path: &str) -> Result<String, RemoteArtifactError> {
    let path = Path::new(remote_path);
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|ext| !ext.is_empty())
        .ok_or_else(|| RemoteArtifactError::InvalidRemotePath {
            path: remote_path.to_string(),
            reason: "missing renderable file extension".into(),
        })?;

    let raw_stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(FALLBACK_LOCAL_FILENAME_STEM);
    let safe_stem = safe_artifact_filename(raw_stem);
    Ok(format!("{safe_stem}.{extension}"))
}

/// Streams bytes from `reader` into `writer` up to `max_bytes`, aborting immediately if exceeded (`PROG-072`).
fn copy_bounded_stream<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    max_bytes: usize,
    host: &str,
) -> Result<usize, RemoteArtifactError> {
    let mut buffer = vec![0u8; SSH_READ_CHUNK_BYTES];
    let mut total_bytes: usize = 0;

    loop {
        let read_count = match reader.read(&mut buffer) {
            Ok(0) => return Ok(total_bytes),
            Ok(count) => count,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(RemoteArtifactError::SshFailed {
                    host: host.to_string(),
                    stderr: format!("stream read failed: {err}"),
                });
            }
        };

        let next_total = total_bytes.checked_add(read_count).ok_or(
            RemoteArtifactError::TransferLimitExceeded {
                host: host.to_string(),
                limit_bytes: max_bytes,
            },
        )?;
        if next_total > max_bytes {
            return Err(RemoteArtifactError::TransferLimitExceeded {
                host: host.to_string(),
                limit_bytes: max_bytes,
            });
        }

        writer
            .write_all(&buffer[..read_count])
            .map_err(|err| RemoteArtifactError::CacheIo {
                context: "write cached artifact bytes".into(),
                message: err.to_string(),
            })?;
        total_bytes = next_total;
    }
}

/// Reads child stdout up to `limit` bytes while draining excess, returning `(bytes, was_truncated)` (`RULE-025`).
fn read_bounded_pipe<R: Read>(mut reader: R, limit: usize) -> (Vec<u8>, bool) {
    let mut captured = Vec::new();
    let mut truncated = false;
    let mut scratch = [0u8; SSH_STDERR_READ_CHUNK_BYTES];
    loop {
        match reader.read(&mut scratch) {
            Ok(0) => break,
            Ok(count) => {
                if captured.len() < limit {
                    let remaining = limit - captured.len();
                    let take = count.min(remaining);
                    captured.extend_from_slice(&scratch[..take]);
                    if count > remaining {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                if err.kind() != ErrorKind::BrokenPipe {
                    eprintln!("owo-mux remote artifact pipe read failed: {err}");
                }
                break;
            }
        }
    }
    (captured, truncated)
}

/// Reads child stderr up to `limit` bytes while draining any excess so the child process never blocks on a full pipe.
fn read_bounded_stderr<R: Read>(reader: R, limit: usize) -> Vec<u8> {
    read_bounded_pipe(reader, limit).0
}

/// Terminates and reaps an aborted child process, logging unexpected errors (`RULE-025`).
fn terminate_child(child: &mut std::process::Child) {
    if let Err(err) = child.kill()
        && err.kind() != ErrorKind::InvalidInput
    {
        eprintln!("owo-mux remote artifact child kill failed: {err}");
    }
    if let Err(err) = child.wait()
        && err.kind() != ErrorKind::InvalidInput
    {
        eprintln!("owo-mux remote artifact child wait failed: {err}");
    }
}

/// Removes a cache directory tree, logging non-`NotFound` errors (`RULE-025`).
fn remove_dir_logging_error(dir: &Path) {
    if let Err(err) = fs::remove_dir_all(dir)
        && err.kind() != ErrorKind::NotFound
    {
        eprintln!(
            "owo-mux remote artifact cache cleanup failed for {}: {err}",
            dir.display()
        );
    }
}
