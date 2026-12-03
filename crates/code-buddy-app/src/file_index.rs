use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use code_buddy_core::{
    HostId, REMOTE_HOMEBREW_PATH_PREFIX, RemoteHostConfig, build_ssh_multiplexed_command_args,
    is_valid_absolute_remote_dir, shell_single_quote,
};

/// Time-to-live for cached `(HostId, workspace_root)` file lists before stale-while-revalidate refresh (`PROG-051`).
pub const FILE_INDEX_CACHE_TTL: Duration = Duration::from_secs(30);
/// Hard cap on indexed file paths retained per workspace so large monorepos never stall search or memory.
pub const MAX_INDEXED_FILES: usize = 10_000;
/// Hard byte cap (1 MiB) on stdout read from local or remote workspace file listing commands.
pub const MAX_INDEX_OUTPUT_BYTES: usize = 1_048_576;
/// Maximum directory depth traversed by the non-git fallback workspace walker.
pub const FALLBACK_WALK_MAX_DEPTH: usize = 4;
/// Directory names skipped during non-git fallback traversal because they contain VCS or build noise.
pub const SKIPPED_WALK_DIRS: &[&str] = &[".git", "target", "node_modules"];

/// Result of indexing files inside a local or remote workspace root.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceFileIndex {
    /// Relative POSIX-style file paths inside the workspace root.
    pub files: Vec<String>,
    /// `true` when indexing stopped at `MAX_INDEXED_FILES` or `MAX_INDEX_OUTPUT_BYTES`.
    pub truncated: bool,
}

/// Remote SSH target metadata required to run a multiplexed file-index command over a warm ControlMaster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFileIndexTarget {
    /// OpenSSH host alias from `~/.ssh/config` or `config.toml` (for example `"devbox"`).
    pub ssh_alias: String,
    /// Optional parsed `RemoteHostConfig` providing `ControlPath` and keepalive settings.
    pub host_config: Option<RemoteHostConfig>,
}

/// Complete specification of a local or remote workspace root to index off-thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileIndexTarget {
    /// Host owning the workspace (`local`, `devbox`, etc.).
    pub host_id: HostId,
    /// Absolute directory path of the workspace root on `host_id`.
    pub root_dir: String,
    /// Remote SSH transport details when indexing a remote Host, or `None` for the local Host.
    pub remote_ssh: Option<RemoteFileIndexTarget>,
}

/// Freshness classification returned by `FileIndexCache::lookup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileCacheStatus {
    /// Entry exists and is younger than `FILE_INDEX_CACHE_TTL`.
    Fresh,
    /// Entry exists but has reached or exceeded `FILE_INDEX_CACHE_TTL` (stale-while-revalidate).
    Stale,
    /// No cached entry exists for this `(HostId, root_dir)` pair.
    Miss,
}

/// Cached workspace file list paired with the monotonic timestamp when it finished indexing.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedWorkspaceFiles {
    /// Indexed file list and truncation flag.
    index: WorkspaceFileIndex,
    /// Monotonic timestamp when this snapshot was stored.
    fetched_at: Instant,
}

/// Per-`(HostId, root_dir)` 30-second cache with generation cancellation for off-thread workspace indexing.
#[derive(Debug, Clone, Default)]
pub struct FileIndexCache {
    /// Cached file lists keyed by `(HostId, normalized_root_dir)`.
    entries: HashMap<(HostId, String), CachedWorkspaceFiles>,
    /// Monotonic generation bumped on every new scan request or modal close so stale jobs are discarded.
    generation: u64,
}

impl FileIndexCache {
    /// Creates an empty workspace file index cache at generation `0`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the active generation counter used to drop stale background indexing completions.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Increments and returns the generation counter, cancelling any older in-flight background scans.
    pub fn bump_generation(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    /// Looks up cached workspace files for `key` at `now`, classifying them as `Fresh`, `Stale`, or `Miss`.
    pub fn lookup(
        &self,
        key: &(HostId, String),
        now: Instant,
    ) -> (FileCacheStatus, Option<&WorkspaceFileIndex>) {
        let Some(entry) = self.entries.get(key) else {
            return (FileCacheStatus::Miss, None);
        };
        if now.saturating_duration_since(entry.fetched_at) < FILE_INDEX_CACHE_TTL {
            (FileCacheStatus::Fresh, Some(&entry.index))
        } else {
            (FileCacheStatus::Stale, Some(&entry.index))
        }
    }

    /// Stores `index` for `key` only when `expected_generation` still matches the active generation.
    pub fn insert_if_generation_matches(
        &mut self,
        expected_generation: u64,
        key: (HostId, String),
        index: WorkspaceFileIndex,
        now: Instant,
    ) -> bool {
        if self.generation != expected_generation {
            return false;
        }
        self.entries.insert(
            key,
            CachedWorkspaceFiles {
                index,
                fetched_at: now,
            },
        );
        true
    }
}

/// Parses NUL-delimited file paths into a bounded `WorkspaceFileIndex`.
///
/// Drops any incomplete trailing segment when `byte_limit_hit` is `true` and the buffer does not
/// end with a NUL terminator, strips leading `./`, and enforces `max_files`.
pub fn parse_nul_delimited_paths(
    raw: &[u8],
    max_files: usize,
    byte_limit_hit: bool,
) -> WorkspaceFileIndex {
    let mut truncated = byte_limit_hit;
    let slice = if byte_limit_hit && !raw.ends_with(&[0]) {
        match raw.iter().rposition(|&b| b == 0) {
            Some(last_nul) => &raw[..=last_nul],
            None => &[],
        }
    } else {
        raw
    };

    let mut files = Vec::new();
    for segment in slice.split(|&b| b == 0) {
        if segment.is_empty() {
            continue;
        }
        let decoded = String::from_utf8_lossy(segment);
        let cleaned = decoded.strip_prefix("./").unwrap_or(decoded.as_ref());
        if cleaned.is_empty() || cleaned.chars().any(char::is_control) {
            continue;
        }
        if files.len() >= max_files {
            truncated = true;
            break;
        }
        files.push(cleaned.to_string());
    }

    WorkspaceFileIndex { files, truncated }
}

/// Builds the bounded POSIX shell command run on a remote SSH Host to list workspace files.
///
/// Prefers `git ls-files --cached --others --exclude-standard -z` inside Git worktrees and falls
/// back to a depth-4 `find` pruning `.git`, `target`, and `node_modules`, hard-capped to 1 MiB.
pub fn build_remote_file_index_command(root_dir: &str) -> String {
    let quoted_root = shell_single_quote(root_dir);
    format!(
        "export PATH=\"{REMOTE_HOMEBREW_PATH_PREFIX}:$PATH\"; \
         cd {quoted_root} 2>/dev/null || exit 1; \
         if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then \
           git ls-files --cached --others --exclude-standard -z; \
         else \
           find . -maxdepth {FALLBACK_WALK_MAX_DEPTH} \\( -name .git -o -name target -o -name node_modules \\) -prune -o -type f -print0; \
         fi | head -c {MAX_INDEX_OUTPUT_BYTES}"
    )
}

/// Builds non-interactive OpenSSH arguments for indexing `root_dir` on a remote Host over its warm ControlMaster.
pub fn build_remote_file_index_ssh_args(
    ssh_alias: &str,
    remote_host_config: Option<&RemoteHostConfig>,
    root_dir: &str,
) -> Vec<String> {
    let remote_command = build_remote_file_index_command(root_dir);
    build_ssh_multiplexed_command_args(ssh_alias, remote_host_config, &remote_command)
}

/// Joins a workspace `root_dir` and `relative_path` cleanly without duplicate slashes.
pub fn join_workspace_path(root_dir: &str, relative_path: &str) -> String {
    let rel = relative_path
        .strip_prefix("./")
        .unwrap_or(relative_path)
        .trim_start_matches('/');
    if rel.is_empty() {
        return root_dir.to_string();
    }
    let trimmed_root = root_dir.trim_end_matches('/');
    if trimmed_root.is_empty() {
        format!("/{rel}")
    } else {
        format!("{trimmed_root}/{rel}")
    }
}

/// Returns `true` when `path` has a local Artifact preview extension (`.html`, `.htm`, `.svg`, or `.wasm`).
pub fn is_local_artifact_previewable(path: &str) -> bool {
    let Some(ext) = Path::new(path).extension().and_then(|value| value.to_str()) else {
        return false;
    };
    ext.eq_ignore_ascii_case("html")
        || ext.eq_ignore_ascii_case("htm")
        || ext.eq_ignore_ascii_case("svg")
        || ext.eq_ignore_ascii_case("wasm")
}

/// Runs `command` while reading at most `MAX_INDEX_OUTPUT_BYTES + 1` bytes from stdout so huge repos never OOM.
fn run_bounded_stdout_command(mut command: Command) -> Result<(bool, Vec<u8>, bool), String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| err.to_string())?;

    let mut buffer = Vec::new();
    let mut byte_limit_hit = false;
    if let Some(stdout) = child.stdout.take() {
        let limit = (MAX_INDEX_OUTPUT_BYTES as u64).saturating_add(1);
        let mut reader = stdout.take(limit);
        if let Err(err) = reader.read_to_end(&mut buffer) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err.to_string());
        }
        if buffer.len() > MAX_INDEX_OUTPUT_BYTES {
            byte_limit_hit = true;
            buffer.truncate(MAX_INDEX_OUTPUT_BYTES);
            let _ = child.kill();
        }
    }

    let status = child.wait().map_err(|err| err.to_string())?;
    let succeeded = status.success() || byte_limit_hit;
    Ok((succeeded, buffer, byte_limit_hit))
}

/// Traverses a non-git local directory up to `max_depth` levels, skipping `.git`, `target`, and `node_modules`.
pub fn walk_local_directory_bounded(
    root: &Path,
    max_depth: usize,
    max_files: usize,
) -> Result<WorkspaceFileIndex, String> {
    if !root.is_dir() {
        return Err(format!("workspace directory not found: {}", root.display()));
    }

    let mut files = Vec::new();
    let mut truncated = false;
    let mut queue: VecDeque<(PathBuf, String, usize)> = VecDeque::new();
    queue.push_back((root.to_path_buf(), String::new(), 0));

    while let Some((dir_path, rel_prefix, depth)) = queue.pop_front() {
        if depth >= max_depth {
            continue;
        }
        let read_dir = match fs::read_dir(&dir_path) {
            Ok(iter) => iter,
            Err(err) if depth == 0 => {
                return Err(format!(
                    "failed to read workspace directory {}: {err}",
                    dir_path.display()
                ));
            }
            Err(_) => continue,
        };
        let mut entries: Vec<fs::DirEntry> = read_dir.filter_map(Result::ok).collect();
        entries.sort_by_key(|entry| entry.file_name());

        for entry in entries {
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            if name.is_empty() || name.chars().any(char::is_control) {
                continue;
            }

            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }

            if file_type.is_dir() {
                if SKIPPED_WALK_DIRS.contains(&name.as_ref()) {
                    continue;
                }
                if depth.saturating_add(1) < max_depth {
                    let rel_path = if rel_prefix.is_empty() {
                        name.into_owned()
                    } else {
                        format!("{rel_prefix}/{name}")
                    };
                    queue.push_back((entry.path(), rel_path, depth.saturating_add(1)));
                }
            } else if file_type.is_file() {
                if files.len() >= max_files {
                    truncated = true;
                    break;
                }
                let rel_path = if rel_prefix.is_empty() {
                    name.into_owned()
                } else {
                    format!("{rel_prefix}/{name}")
                };
                files.push(rel_path);
            }
        }
        if truncated {
            break;
        }
    }

    files.sort();
    Ok(WorkspaceFileIndex { files, truncated })
}

/// Indexes a local workspace directory via `git ls-files`, falling back to a bounded depth-4 walk for non-git dirs.
pub fn index_local_workspace(root: &Path) -> Result<WorkspaceFileIndex, String> {
    if !root.is_dir() {
        return Err(format!("workspace directory not found: {}", root.display()));
    }

    let mut git_cmd = Command::new("git");
    git_cmd.arg("-C").arg(root).args([
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "-z",
    ]);

    if let Ok((true, raw, byte_limit_hit)) = run_bounded_stdout_command(git_cmd) {
        return Ok(parse_nul_delimited_paths(
            &raw,
            MAX_INDEXED_FILES,
            byte_limit_hit,
        ));
    }

    walk_local_directory_bounded(root, FALLBACK_WALK_MAX_DEPTH, MAX_INDEXED_FILES)
}

/// Indexes a remote workspace directory over the Host's warm OpenSSH ControlMaster socket.
pub fn index_remote_workspace(
    ssh_alias: &str,
    remote_host_config: Option<&RemoteHostConfig>,
    root_dir: &str,
) -> Result<WorkspaceFileIndex, String> {
    if !is_valid_absolute_remote_dir(root_dir) {
        return Err(format!("invalid remote workspace path: {root_dir:?}"));
    }
    let ssh_args = build_remote_file_index_ssh_args(ssh_alias, remote_host_config, root_dir);
    let mut ssh_cmd = Command::new("ssh");
    ssh_cmd.args(ssh_args);

    let (succeeded, raw, byte_limit_hit) = run_bounded_stdout_command(ssh_cmd)?;
    if !succeeded {
        return Err(format!("failed to list remote files on {ssh_alias}"));
    }
    let capped_by_remote_head = byte_limit_hit || raw.len() >= MAX_INDEX_OUTPUT_BYTES;
    Ok(parse_nul_delimited_paths(
        &raw,
        MAX_INDEXED_FILES,
        capped_by_remote_head,
    ))
}

/// Indexes either a local or remote `FileIndexTarget` off the UI thread.
pub fn index_workspace_target(target: &FileIndexTarget) -> Result<WorkspaceFileIndex, String> {
    match &target.remote_ssh {
        Some(remote) => index_remote_workspace(
            &remote.ssh_alias,
            remote.host_config.as_ref(),
            &target.root_dir,
        ),
        None => index_local_workspace(Path::new(&target.root_dir)),
    }
}
