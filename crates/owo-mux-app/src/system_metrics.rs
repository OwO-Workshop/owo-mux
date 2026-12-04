use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use owo_mux_core::{
    AgentUsageMetrics, AgySessionContext, AgyUsageThrottleCache, CoreError, CpuMetrics,
    CpuTicksSample, DEFAULT_TOP_MEMORY_PROCESS_LIMIT, HostId, RemoteHostConfig,
    SYSTEM_MONITOR_INITIAL_CPU_SAMPLE_MS, SystemMetricsSnapshot, UsageCacheState,
    build_remote_metrics_collection_script_with_agy, build_remote_usage_cache_script_with_options,
    build_ssh_multiplexed_command_args, compute_cpu_metrics, current_epoch_ms,
    expand_tilde_path_with_home, load_agy_session_context_from_home, load_usage_cache_from_env,
    parse_agy_usage_json, parse_collected_metrics_output_with_agy,
    parse_collected_usage_and_context_output, parse_df_storage, parse_ps_memory_by_process,
    parse_top_cpu_usage, resolve_owo_home_from_env, usage_cache_candidate_paths_with_env,
};

use crate::macos_qos::{ScopedThreadQos, ThreadQosClass};

/// Relative paths under `$HOME` searched for the `agy` CLI binary when it is not on `$PATH` (`PROG-051`).
const AGY_HOME_RELATIVE_BIN_CANDIDATES: [&str; 2] =
    [".local/bin/agy", ".gemini/antigravity-cli/bin/agy"];
/// Standard macOS/POSIX absolute paths searched for the `agy` CLI binary after `$PATH` and `$HOME` (`PROG-051`).
const AGY_SYSTEM_BIN_CANDIDATES: [&str; 2] = ["/opt/homebrew/bin/agy", "/usr/local/bin/agy"];

/// Target Host descriptor passed to the background Utility-QoS System Monitor collector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetricsHostTarget {
    /// Collect metrics locally on this machine using native Mach/sysctl/vm_stat/ps/df calls.
    Local {
        /// Registered local Host identifier.
        host_id: HostId,
    },
    /// Collect metrics over a remote Host's warm batch-mode OpenSSH connection.
    RemoteSsh {
        /// Registered remote Host identifier.
        host_id: HostId,
        /// OpenSSH host alias from `~/.ssh/config`.
        ssh_alias: String,
        /// Optional parsed `RemoteHostConfig` supplying the warm `ControlPath` and keepalive timeouts.
        remote_config: Option<Box<RemoteHostConfig>>,
    },
}

impl MetricsHostTarget {
    /// Returns the `HostId` targeted by this collector descriptor.
    pub fn host_id(&self) -> &HostId {
        match self {
            Self::Local { host_id } | Self::RemoteSsh { host_id, .. } => host_id,
        }
    }
}

/// Collects a live `SystemMetricsSnapshot` for `target` on `ThreadQosClass::Utility` (Apple Silicon E-cores).
///
/// Reuses `previous_cpu_ticks` when available for zero-sleep CPU deltas; otherwise samples a short
/// `SYSTEM_MONITOR_INITIAL_CPU_SAMPLE_MS` window so the initial snapshot shows accurate per-core CPU %.
pub fn collect_metrics_for_host(
    target: &MetricsHostTarget,
    previous_cpu_ticks: Option<&CpuTicksSample>,
) -> Result<SystemMetricsSnapshot, CoreError> {
    collect_metrics_for_host_with_override(target, previous_cpu_ticks, None)
}

/// Variant of `collect_metrics_for_host` honoring an optional `[bridges] usage_tsv_path` override.
pub fn collect_metrics_for_host_with_override(
    target: &MetricsHostTarget,
    previous_cpu_ticks: Option<&CpuTicksSample>,
    explicit_usage_override: Option<&str>,
) -> Result<SystemMetricsSnapshot, CoreError> {
    let _qos = ScopedThreadQos::new(ThreadQosClass::Utility);
    match target {
        MetricsHostTarget::Local { host_id } => collect_local_metrics_with_options(
            host_id.clone(),
            previous_cpu_ticks,
            explicit_usage_override,
            true,
        ),
        MetricsHostTarget::RemoteSsh {
            host_id,
            ssh_alias,
            remote_config,
        } => collect_remote_metrics_with_options(
            host_id.clone(),
            ssh_alias,
            remote_config.as_deref(),
            previous_cpu_ticks,
            true,
        ),
    }
}

/// Collects live CPU/RAM/Disk `SystemMetricsSnapshot` plus optional agent usage and `agy` session context
/// for the Bottom Status Bar on Apple Silicon E-cores (`ThreadQosClass::Utility`).
///
/// Reuses `previous_cpu_ticks` for zero-sleep CPU deltas. When `collect_usage` is `false`, skips reading
/// `usage.txt` and never spawns `agy usage --json`.
pub fn collect_status_bar_metrics_for_host(
    target: &MetricsHostTarget,
    previous_cpu_ticks: Option<&CpuTicksSample>,
    collect_usage: bool,
    active_agy_cwd: Option<&str>,
    explicit_usage_override: Option<&str>,
) -> Result<(SystemMetricsSnapshot, Option<AgySessionContext>), CoreError> {
    let _qos = ScopedThreadQos::new(ThreadQosClass::Utility);
    match target {
        MetricsHostTarget::Local { host_id } => {
            let snapshot = collect_local_metrics_with_options(
                host_id.clone(),
                previous_cpu_ticks,
                explicit_usage_override,
                collect_usage,
            )?;
            let agy_context = read_local_agy_session_context(active_agy_cwd);
            Ok((snapshot, agy_context))
        }
        MetricsHostTarget::RemoteSsh {
            host_id,
            ssh_alias,
            remote_config,
        } => {
            let snapshot = collect_remote_metrics_with_options(
                host_id.clone(),
                ssh_alias,
                remote_config.as_deref(),
                previous_cpu_ticks,
                collect_usage,
            )?;
            let agy_context = if active_agy_cwd.is_some() {
                collect_usage_and_agy_context_for_host_with_override(
                    target,
                    active_agy_cwd,
                    explicit_usage_override,
                )
                .ok()
                .and_then(|(_, _, ctx)| ctx)
            } else {
                None
            };
            Ok((snapshot, agy_context))
        }
    }
}

/// Returns current wall-clock Unix epoch seconds via `owo_mux_core::current_epoch_ms` (`RULE-027`).
pub(crate) fn current_epoch_secs() -> i64 {
    (current_epoch_ms() / 1_000) as i64
}

/// Returns the process-wide per-Host 60 s throttle cache shared by the Bottom Status Bar and System Monitor (`RULE-027`).
fn agy_usage_throttle_cache() -> &'static Mutex<AgyUsageThrottleCache> {
    static CACHE: OnceLock<Mutex<AgyUsageThrottleCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(AgyUsageThrottleCache::default()))
}

/// RAII guard owning an in-flight per-Host `agy usage --json` fallback slot so early returns or SSH errors never wedge throttling.
struct AgyUsageProbeGuard {
    /// Host identifier whose in-flight probe slot is currently claimed.
    host_id: HostId,
    /// `true` once `finish` has recorded the final probe outcome.
    finished: bool,
}

impl AgyUsageProbeGuard {
    /// Attempts to claim the 60 s `agy usage --json` fallback slot for `host_id` at `local_now_epoch_secs`.
    fn begin(host_id: HostId, local_now_epoch_secs: i64) -> Option<Self> {
        let claimed = {
            let mut cache = agy_usage_throttle_cache()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            cache.try_begin_probe(&host_id, local_now_epoch_secs)
        };
        if claimed {
            Some(Self {
                host_id,
                finished: false,
            })
        } else {
            None
        }
    }

    /// Finalizes the probe slot, recording a cooldown attempt only when `agy_attempted` is `true`.
    fn finish(
        mut self,
        agy_attempted: bool,
        metrics: Option<AgentUsageMetrics>,
        local_now_epoch_secs: i64,
    ) {
        self.finished = true;
        let mut cache = agy_usage_throttle_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.finish_probe(&self.host_id, agy_attempted, metrics, local_now_epoch_secs);
    }
}

impl Drop for AgyUsageProbeGuard {
    fn drop(&mut self) {
        if !self.finished {
            let mut cache = agy_usage_throttle_cache()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            cache.cancel_probe(&self.host_id);
        }
    }
}

/// Returns the cached `agy usage --json` metrics for `host_id`, if any have been collected.
fn cached_agy_usage_for_host(host_id: &HostId) -> Option<AgentUsageMetrics> {
    let cache = agy_usage_throttle_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.cached_metrics(host_id).cloned()
}

/// Clears the 60 s `agy usage --json` fallback cooldown for `host_id` so an explicit refresh probes immediately.
pub fn invalidate_agy_usage_cache_for_host(host_id: &HostId) {
    let mut cache = agy_usage_throttle_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.clear_host_cooldown(host_id);
}

/// Clears the 60 s `agy usage --json` fallback cooldown across every Host so an explicit `⌘R` refresh probes immediately.
pub fn invalidate_all_agy_usage_caches() {
    let mut cache = agy_usage_throttle_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.clear_all_cooldowns();
}

/// Returns `true` when `usage.txt` cache state is missing, unreadable, or stale (`> 300 s`) and should fall back to `agy usage --json`.
const fn usage_cache_needs_agy_fallback(state: &UsageCacheState, now_epoch_secs: i64) -> bool {
    match state {
        UsageCacheState::Available(usage) => usage.is_stale(now_epoch_secs),
        UsageCacheState::Missing | UsageCacheState::Unreadable => true,
    }
}

/// Returns `true` when `path` points to a regular executable file on this OS.
fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Resolves the `agy` CLI binary across `path_env`, standard `$HOME` locations, and system Homebrew/POSIX paths (`PROG-038`).
fn resolve_agy_binary_from(path_env: Option<&OsStr>, home_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            let candidate = dir.join("agy");
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    if let Some(home) = home_dir {
        for rel in AGY_HOME_RELATIVE_BIN_CANDIDATES {
            let candidate = home.join(rel);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    for abs in AGY_SYSTEM_BIN_CANDIDATES {
        let candidate = Path::new(abs);
        if is_executable_file(candidate) {
            return Some(candidate.to_path_buf());
        }
    }
    None
}

/// Resolves the local `agy` CLI binary using live `PATH` and `HOME` environment variables.
fn resolve_local_agy_binary() -> Option<PathBuf> {
    let path_env = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").map(PathBuf::from);
    resolve_agy_binary_from(path_env.as_deref(), home.as_deref())
}

/// Resolves an optional `[bridges] usage_tsv_path` override, expanding `${OWO_HOME}`, `$OWO_HOME`, and `~/` (`RULE-027`).
fn resolve_explicit_usage_path(
    explicit_override: Option<&str>,
    owo_home_env: Option<&str>,
    home_dir: &Path,
) -> Option<PathBuf> {
    let raw = explicit_override.map(str::trim).filter(|s| !s.is_empty())?;
    let owo_home = resolve_owo_home_from_env(owo_home_env, home_dir);
    let expanded_var = if let Some(rest) = raw.strip_prefix("${OWO_HOME}") {
        format!("{}{rest}", owo_home.display())
    } else if let Some(rest) = raw
        .strip_prefix("$OWO_HOME")
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
    {
        format!("{}{rest}", owo_home.display())
    } else {
        raw.to_string()
    };
    expand_tilde_path_with_home(&expanded_var, Some(home_dir)).ok()
}

/// Resolves `(owo_home_env, home_path, explicit_usage_path)` from the current process environment (`RULE-027`).
fn resolve_local_usage_env(
    explicit_override: Option<&str>,
) -> Option<(Option<String>, PathBuf, Option<PathBuf>)> {
    let home = std::env::var("HOME").ok()?;
    if home.trim().is_empty() {
        return None;
    }
    let home_path = PathBuf::from(home);
    let owo_home = std::env::var("OWO_HOME").ok();
    let explicit = resolve_explicit_usage_path(explicit_override, owo_home.as_deref(), &home_path);
    Some((owo_home, home_path, explicit))
}

/// Fast passive check returning `true` only when at least one local `$OWO_HOME/cache/usage.txt` candidate exists on disk.
pub(crate) fn local_usage_cache_file_present(explicit_override: Option<&str>) -> bool {
    let Some((owo_home, home_path, explicit)) = resolve_local_usage_env(explicit_override) else {
        return false;
    };
    usage_cache_candidate_paths_with_env(owo_home.as_deref(), &home_path, explicit.as_deref())
        .iter()
        .any(|path| std::fs::symlink_metadata(path).is_ok())
}

/// Reads and parses the local `$OWO_HOME` agent usage cache via `load_usage_cache_from_env` (`RULE-027`).
fn read_local_usage_cache(explicit_override: Option<&str>) -> UsageCacheState {
    let Some((owo_home, home_path, explicit)) = resolve_local_usage_env(explicit_override) else {
        return UsageCacheState::Missing;
    };
    load_usage_cache_from_env(owo_home.as_deref(), &home_path, explicit.as_deref())
}

/// Resolves local Host usage: uses fresh `usage.txt` first, falling back to throttled `agy usage --json` (`RULE-027`).
fn resolve_local_usage_with_agy_fallback(
    host_id: &HostId,
    file_usage: UsageCacheState,
    now_epoch_secs: i64,
) -> UsageCacheState {
    if !usage_cache_needs_agy_fallback(&file_usage, now_epoch_secs) {
        return file_usage;
    }
    if let Some(guard) = AgyUsageProbeGuard::begin(host_id.clone(), now_epoch_secs) {
        let parsed = resolve_local_agy_binary()
            .and_then(|binary| run_local_command_path(&binary, &["usage", "--json"]))
            .and_then(|stdout| parse_agy_usage_json(&stdout, now_epoch_secs));
        guard.finish(true, parsed.clone(), current_epoch_secs());
        if let Some(fresh) = parsed {
            return UsageCacheState::Available(fresh);
        }
    }
    if let Some(cached) = cached_agy_usage_for_host(host_id) {
        return UsageCacheState::Available(cached);
    }
    file_usage
}

/// Reconciles remote `===USAGE===` and optional `===AGY_USAGE===` sections with the per-Host 60 s throttle cache (`RULE-027`).
fn resolve_remote_usage_with_agy_cache(
    host_id: &HostId,
    file_usage: UsageCacheState,
    remote_epoch_secs: i64,
    agy_usage_attempted: bool,
    agy_usage: Option<AgentUsageMetrics>,
    probe_guard: Option<AgyUsageProbeGuard>,
    local_now_epoch_secs: i64,
) -> UsageCacheState {
    if let Some(guard) = probe_guard {
        guard.finish(
            agy_usage_attempted,
            agy_usage.clone(),
            local_now_epoch_secs,
        );
    }
    if !usage_cache_needs_agy_fallback(&file_usage, remote_epoch_secs) {
        return file_usage;
    }
    if let Some(fresh) = agy_usage {
        return UsageCacheState::Available(fresh);
    }
    if let Some(cached) = cached_agy_usage_for_host(host_id) {
        return UsageCacheState::Available(cached);
    }
    file_usage
}

/// Reads local `agy` session transcript context for `active_cwd` under `$HOME`, if present.
pub(crate) fn read_local_agy_session_context(active_cwd: Option<&str>) -> Option<AgySessionContext> {
    let cwd = active_cwd?.trim();
    if cwd.is_empty() {
        return None;
    }
    let home = std::env::var("HOME")
        .ok()
        .filter(|home| !home.trim().is_empty())?;
    load_agy_session_context_from_home(Path::new(&home), cwd)
}

/// Executes a remote POSIX shell probe over a Host's warm multiplexed SSH connection and returns stdout (`RULE-027`).
fn run_remote_ssh_script(
    op_name: &'static str,
    ssh_alias: &str,
    remote_config: Option<&RemoteHostConfig>,
    script: &str,
) -> Result<String, CoreError> {
    let ssh_args = build_ssh_multiplexed_command_args(ssh_alias, remote_config, script);
    let output = Command::new("ssh")
        .args(&ssh_args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| {
            CoreError::backend(
                op_name,
                format!("failed to launch ssh for `{ssh_alias}`: {err}"),
            )
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("exit status {}", output.status)
        } else {
            stderr
        };
        return Err(CoreError::backend(
            op_name,
            format!("ssh probe failed on `{ssh_alias}`: {detail}"),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Collects the agent usage state (with throttled `agy usage --json` fallback), Host wall-clock epoch,
/// and optional direct `agy` per-session transcript context for `active_cwd` on Apple Silicon E-cores (`ThreadQosClass::Utility`).
///
/// Local reads resolve `$OWO_HOME/cache/usage.txt` -> `~/.owo/cache/usage.txt` -> `~/context/cache/usage.txt`
/// -> `~/.claude/statusline/usage.txt` before falling back to `agy usage --json`. Remote SSH reads
/// piggyback both fallback usage and `agy` transcript tail extraction onto a single warm multiplexed SSH round trip.
pub fn collect_usage_and_agy_context_for_host(
    target: &MetricsHostTarget,
    active_cwd: Option<&str>,
) -> Result<(UsageCacheState, i64, Option<AgySessionContext>), CoreError> {
    collect_usage_and_agy_context_for_host_with_override(target, active_cwd, None)
}

/// Variant of `collect_usage_and_agy_context_for_host` honoring an optional `[bridges] usage_tsv_path` override.
pub fn collect_usage_and_agy_context_for_host_with_override(
    target: &MetricsHostTarget,
    active_cwd: Option<&str>,
    explicit_override: Option<&str>,
) -> Result<(UsageCacheState, i64, Option<AgySessionContext>), CoreError> {
    let _qos = ScopedThreadQos::new(ThreadQosClass::Utility);
    let now_epoch_secs = current_epoch_secs();
    match target {
        MetricsHostTarget::Local { host_id } => {
            let file_usage = read_local_usage_cache(explicit_override);
            let usage = if explicit_override.is_some() {
                file_usage
            } else {
                resolve_local_usage_with_agy_fallback(host_id, file_usage, now_epoch_secs)
            };
            let agy_context = read_local_agy_session_context(active_cwd);
            Ok((usage, now_epoch_secs, agy_context))
        }
        MetricsHostTarget::RemoteSsh {
            host_id,
            ssh_alias,
            remote_config,
        } => {
            let probe_guard = AgyUsageProbeGuard::begin(host_id.clone(), now_epoch_secs);
            let script =
                build_remote_usage_cache_script_with_options(active_cwd, probe_guard.is_some());
            let stdout = run_remote_ssh_script(
                "collect_usage_and_agy_context_for_host",
                ssh_alias,
                remote_config.as_deref(),
                &script,
            )?;
            let probe = parse_collected_usage_and_context_output(&stdout, now_epoch_secs);
            let usage = resolve_remote_usage_with_agy_cache(
                host_id,
                probe.usage_cache,
                probe.epoch_secs,
                probe.agy_usage_attempted,
                probe.agy_usage,
                probe_guard,
                current_epoch_secs(),
            );
            Ok((usage, probe.epoch_secs, probe.agy_context))
        }
    }
}

/// Collects only the agent usage cache TSV (with throttled `agy usage --json` fallback) and Host wall-clock epoch
/// for `target` on Apple Silicon E-cores (`ThreadQosClass::Utility`).
pub fn collect_usage_cache_for_host(
    target: &MetricsHostTarget,
) -> Result<(UsageCacheState, i64), CoreError> {
    let (usage, epoch_secs, _context) = collect_usage_and_agy_context_for_host(target, None)?;
    Ok((usage, epoch_secs))
}

/// Executes a local non-interactive utility command by path and returns UTF-8 stdout on zero exit status (`RULE-027`).
fn run_local_command_path(program: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Executes a local non-interactive utility command and returns UTF-8 stdout on zero exit status.
fn run_local_command(program: &str, args: &[&str]) -> Option<String> {
    run_local_command_path(Path::new(program), args)
}

/// Collects live metrics from the local machine using native Mach CPU ticks + OS tools.
fn collect_local_metrics_with_options(
    host_id: HostId,
    previous_cpu_ticks: Option<&CpuTicksSample>,
    explicit_usage_override: Option<&str>,
    collect_usage: bool,
) -> Result<SystemMetricsSnapshot, CoreError> {
    let collected_at_epoch_secs = current_epoch_secs();
    let ticks_first = read_local_cpu_ticks();
    let (cpu, raw_cpu_ticks) = match (previous_cpu_ticks, ticks_first) {
        (Some(prev), Some(curr)) if !curr.per_core.is_empty() => {
            let computed = compute_cpu_metrics(prev, &curr).unwrap_or_default();
            (computed, Some(curr))
        }
        (None, Some(first)) if !first.per_core.is_empty() => {
            thread::sleep(Duration::from_millis(SYSTEM_MONITOR_INITIAL_CPU_SAMPLE_MS));
            if let Some(second) = read_local_cpu_ticks()
                && !second.per_core.is_empty()
            {
                let computed = compute_cpu_metrics(&first, &second).unwrap_or_default();
                (computed, Some(second))
            } else {
                (fallback_local_top_cpu(first.per_core.len()), Some(first))
            }
        }
        _ => (fallback_local_top_cpu(0), None),
    };

    let memory = collect_local_memory();
    let ps_raw = run_local_command("ps", &["-axo", "rss=,comm="]).unwrap_or_default();
    let top_processes = parse_ps_memory_by_process(&ps_raw, DEFAULT_TOP_MEMORY_PROCESS_LIMIT);

    let df_raw = run_local_command("df", &["-Pk"]).unwrap_or_default();
    let storage = parse_df_storage(&df_raw);

    let agent_usage = if collect_usage {
        let file_usage = read_local_usage_cache(explicit_usage_override);
        if explicit_usage_override.is_some() {
            file_usage
        } else {
            resolve_local_usage_with_agy_fallback(&host_id, file_usage, collected_at_epoch_secs)
        }
    } else {
        UsageCacheState::Missing
    };

    Ok(SystemMetricsSnapshot {
        host_id,
        collected_at_epoch_secs,
        cpu,
        memory,
        top_processes,
        storage,
        agent_usage,
        raw_cpu_ticks,
    })
}

/// Falls back to `top -l 1 -n 0` on macOS when Mach per-core ticks are unavailable.
fn fallback_local_top_cpu(core_count: usize) -> CpuMetrics {
    let global_percent = run_local_command("top", &["-l", "1", "-n", "0", "-stats", "pid"])
        .and_then(|stdout| parse_top_cpu_usage(&stdout))
        .unwrap_or(0.0);
    CpuMetrics {
        global_percent,
        per_core_percent: vec![0.0; core_count],
    }
}

/// Collects local RAM and Swap counters using macOS `sysctl` + `vm_stat` (or `/proc/meminfo` on Linux).
fn collect_local_memory() -> owo_mux_core::MemoryMetrics {
    #[cfg(target_os = "macos")]
    {
        let memsize_raw = run_local_command("sysctl", &["-n", "hw.memsize"]).unwrap_or_default();
        let swap_raw = run_local_command("sysctl", &["-n", "vm.swapusage"]).unwrap_or_default();
        let vm_stat_raw = run_local_command("vm_stat", &[]).unwrap_or_default();
        owo_mux_core::parse_macos_memory(&memsize_raw, &vm_stat_raw, &swap_raw).unwrap_or_default()
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|raw| owo_mux_core::parse_linux_meminfo(&raw))
            .unwrap_or_default()
    }
}

/// Collects live metrics from a remote Host over its warm batch-mode OpenSSH connection (`RULE-027`).
fn collect_remote_metrics_with_options(
    host_id: HostId,
    ssh_alias: &str,
    remote_config: Option<&RemoteHostConfig>,
    previous_cpu_ticks: Option<&CpuTicksSample>,
    collect_usage: bool,
) -> Result<SystemMetricsSnapshot, CoreError> {
    let local_now = current_epoch_secs();
    let probe_guard = if collect_usage {
        AgyUsageProbeGuard::begin(host_id.clone(), local_now)
    } else {
        None
    };
    let script = build_remote_metrics_collection_script_with_agy(
        previous_cpu_ticks.is_none(),
        probe_guard.is_some(),
    );
    let stdout = run_remote_ssh_script("collect_remote_metrics", ssh_alias, remote_config, &script)?;
    let mut probe = parse_collected_metrics_output_with_agy(
        host_id.clone(),
        &stdout,
        previous_cpu_ticks,
        local_now,
    )?;
    if collect_usage {
        let resolved_usage = resolve_remote_usage_with_agy_cache(
            &host_id,
            probe.snapshot.agent_usage,
            probe.snapshot.collected_at_epoch_secs,
            probe.agy_usage_attempted,
            probe.agy_usage,
            probe_guard,
            current_epoch_secs(),
        );
        probe.snapshot.agent_usage = resolved_usage;
    } else {
        probe.snapshot.agent_usage = UsageCacheState::Missing;
    }
    Ok(probe.snapshot)
}

#[cfg(target_os = "macos")]
mod macos_cpu_ffi {
    use std::ffi::{c_int, c_uint};
    use std::ptr;

    use owo_mux_core::{CpuCoreTicks, CpuTicksSample};

    /// Mach `PROCESSOR_CPU_LOAD_INFO` flavor selector from `<mach/processor_info.h>`.
    const PROCESSOR_CPU_LOAD_INFO: c_int = 2;
    /// Mach `CPU_STATE_MAX` ticks per core (`user`, `system`, `idle`, `nice`).
    const CPU_STATE_MAX: usize = 4;
    /// Mach `KERN_SUCCESS` return code.
    const KERN_SUCCESS: c_int = 0;

    // SAFETY: Signatures match Apple's macOS SDK headers `<mach/mach_host.h>`, `<mach/mach_init.h>`, `<mach/mach_port.h>`, and `<mach/vm_map.h>`.
    unsafe extern "C" {
        static mach_task_self_: c_uint;
        fn mach_host_self() -> c_uint;
        fn mach_port_deallocate(task: c_uint, name: c_uint) -> c_int;
        fn host_processor_info(
            host: c_uint,
            flavor: c_int,
            out_processor_count: *mut c_uint,
            out_processor_info: *mut *mut c_int,
            out_processor_info_cnt: *mut c_uint,
        ) -> c_int;
        fn vm_deallocate(target_task: c_uint, address: usize, size: usize) -> c_int;
    }

    /// Reads per-core cumulative Mach CPU tick counters directly from the kernel without spawning a subprocess.
    pub(super) fn read_macos_cpu_ticks() -> Option<CpuTicksSample> {
        let mut cpu_count: c_uint = 0;
        let mut info_ptr: *mut c_int = ptr::null_mut();
        let mut info_len: c_uint = 0;

        // SAFETY: `mach_host_self()` returns a send right that is immediately released via `mach_port_deallocate` after `host_processor_info`.
        let status = unsafe {
            let host = mach_host_self();
            let kr = host_processor_info(
                host,
                PROCESSOR_CPU_LOAD_INFO,
                &mut cpu_count,
                &mut info_ptr,
                &mut info_len,
            );
            let _ = mach_port_deallocate(mach_task_self_, host);
            kr
        };
        if status != KERN_SUCCESS || info_ptr.is_null() {
            return None;
        }

        let total_ints = info_len as usize;
        let expected_cores = cpu_count as usize;
        let readable_cores = expected_cores.min(total_ints / CPU_STATE_MAX);
        let mut per_core = Vec::with_capacity(readable_cores);

        // SAFETY: `info_ptr` points to `total_ints` initialized `c_int` values allocated by Mach until `vm_deallocate`.
        let slice = unsafe { std::slice::from_raw_parts(info_ptr, total_ints) };
        for core_idx in 0..readable_cores {
            let base = core_idx * CPU_STATE_MAX;
            per_core.push(CpuCoreTicks {
                user: u64::from(slice[base] as u32),
                system: u64::from(slice[base + 1] as u32),
                idle: u64::from(slice[base + 2] as u32),
                nice: u64::from(slice[base + 3] as u32),
            });
        }

        let byte_len = total_ints.saturating_mul(std::mem::size_of::<c_int>());
        // SAFETY: Releases the Mach-allocated buffer returned by `host_processor_info` in the current task's address space.
        let _ = unsafe { vm_deallocate(mach_task_self_, info_ptr as usize, byte_len) };

        Some(CpuTicksSample { per_core })
    }
}

/// Reads per-core cumulative CPU ticks locally (Mach `host_processor_info` on macOS, `/proc/stat` elsewhere).
fn read_local_cpu_ticks() -> Option<CpuTicksSample> {
    #[cfg(target_os = "macos")]
    {
        macos_cpu_ffi::read_macos_cpu_ticks()
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_to_string("/proc/stat")
            .ok()
            .map(|raw| owo_mux_core::parse_cpu_ticks(&raw))
            .filter(|sample| !sample.per_core.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;

    use owo_mux_core::{AgentUsageMetrics, HostId, UsageCacheState};

    use super::{
        AgyUsageProbeGuard, MetricsHostTarget, collect_metrics_for_host,
        collect_status_bar_metrics_for_host, collect_usage_and_agy_context_for_host,
        collect_usage_cache_for_host, invalidate_agy_usage_cache_for_host,
        invalidate_all_agy_usage_caches, resolve_agy_binary_from,
        resolve_remote_usage_with_agy_cache,
    };

    #[test]
    fn collects_local_usage_cache_with_valid_epoch() -> Result<(), Box<dyn std::error::Error>> {
        let target = MetricsHostTarget::Local {
            host_id: HostId::new("local"),
        };
        let (_state, epoch_secs) = collect_usage_cache_for_host(&target)?;
        assert!(epoch_secs > 0);
        let (_state2, epoch_secs2, _ctx) = collect_usage_and_agy_context_for_host(&target, None)?;
        assert!(epoch_secs2 > 0);
        Ok(())
    }

    #[test]
    fn resolves_agy_binary_across_path_and_home_fallbacks() -> Result<(), Box<dyn std::error::Error>>
    {
        let root = std::env::temp_dir().join(format!("owo-mux-agy-bin-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let local_bin = root.join(".local/bin");
        let gemini_bin = root.join(".gemini/antigravity-cli/bin");
        let custom_path_dir = root.join("custom-path");
        fs::create_dir_all(&local_bin)?;
        fs::create_dir_all(&gemini_bin)?;
        fs::create_dir_all(&custom_path_dir)?;

        let gemini_agy = gemini_bin.join("agy");
        fs::write(&gemini_agy, "#!/bin/sh\nexit 0\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&gemini_agy, fs::Permissions::from_mode(0o755))?;
        }
        assert_eq!(
            resolve_agy_binary_from(Some(&OsString::from(&custom_path_dir)), Some(&root)),
            Some(gemini_agy.clone())
        );

        let local_agy = local_bin.join("agy");
        fs::write(&local_agy, "#!/bin/sh\nexit 0\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&local_agy, fs::Permissions::from_mode(0o755))?;
        }
        assert_eq!(
            resolve_agy_binary_from(Some(&OsString::from(&custom_path_dir)), Some(&root)),
            Some(local_agy.clone())
        );

        let path_agy = custom_path_dir.join("agy");
        fs::write(&path_agy, "#!/bin/sh\nexit 0\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path_agy, fs::Permissions::from_mode(0o755))?;
        }
        assert_eq!(
            resolve_agy_binary_from(Some(&OsString::from(&custom_path_dir)), Some(&root)),
            Some(path_agy)
        );

        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn reconciles_remote_usage_fallback_and_60s_per_host_cache() {
        let host = HostId::new("remote-agy-fallback-test-host");
        let agy_metrics = AgentUsageMetrics {
            epoch_secs: 2_000,
            five_hour_percent: 32.0,
            five_hour_reset: "3h43m".into(),
            seven_day_percent: 49.0,
            seven_day_reset: "6d12h".into(),
            pace_percent: -42,
        };
        let guard = AgyUsageProbeGuard::begin(host.clone(), 2_000);
        assert!(guard.is_some());
        let resolved = resolve_remote_usage_with_agy_cache(
            &host,
            UsageCacheState::Missing,
            2_000,
            true,
            Some(agy_metrics.clone()),
            guard,
            2_000,
        );
        assert_eq!(resolved, UsageCacheState::Available(agy_metrics.clone()));

        assert!(AgyUsageProbeGuard::begin(host.clone(), 2_030).is_none());
        let throttled = resolve_remote_usage_with_agy_cache(
            &host,
            UsageCacheState::Missing,
            2_030,
            false,
            None,
            None,
            2_030,
        );
        assert_eq!(throttled, UsageCacheState::Available(agy_metrics));

        let fresh_file = AgentUsageMetrics {
            epoch_secs: 2_025,
            five_hour_percent: 10.0,
            five_hour_reset: "4h".into(),
            seven_day_percent: 5.0,
            seven_day_reset: "6d".into(),
            pace_percent: 2,
        };
        let file_wins = resolve_remote_usage_with_agy_cache(
            &host,
            UsageCacheState::Available(fresh_file.clone()),
            2_030,
            false,
            None,
            None,
            2_030,
        );
        assert_eq!(file_wins, UsageCacheState::Available(fresh_file));
    }

    #[test]
    fn collects_local_metrics_snapshot_with_cpu_memory_processes_and_storage()
    -> Result<(), Box<dyn std::error::Error>> {
        let target = MetricsHostTarget::Local {
            host_id: HostId::new("local"),
        };
        let first = collect_metrics_for_host(&target, None)?;
        assert_eq!(first.host_id, HostId::new("local"));
        assert!(first.memory.ram_total_bytes > 0);
        assert!(first.memory.ram_used_bytes <= first.memory.ram_total_bytes);
        assert!(!first.top_processes.is_empty());
        assert!(!first.storage.is_empty());
        assert!((0.0..=100.0).contains(&first.cpu.global_percent));

        let second = collect_metrics_for_host(&target, first.raw_cpu_ticks.as_ref())?;
        assert!((0.0..=100.0).contains(&second.cpu.global_percent));
        assert_eq!(
            second.cpu.per_core_percent.len(),
            first.cpu.per_core_percent.len()
        );

        let (status_snap, agy_ctx) = collect_status_bar_metrics_for_host(
            &target,
            second.raw_cpu_ticks.as_ref(),
            false,
            None,
            None,
        )?;
        assert_eq!(status_snap.host_id, HostId::new("local"));
        assert_eq!(status_snap.agent_usage, UsageCacheState::Missing);
        assert!(status_snap.memory.ram_total_bytes > 0);
        assert!(!status_snap.storage.is_empty());
        assert!(status_snap.raw_cpu_ticks.is_some());
        assert!(agy_ctx.is_none());
        Ok(())
    }

    #[test]
    fn invalidate_agy_usage_cache_helpers_bypass_60s_cooldown_for_target_and_all_hosts()
    -> Result<(), Box<dyn std::error::Error>> {
        let host_a = HostId::new("test-cmd-r-invalidate-host-a");
        let host_b = HostId::new("test-cmd-r-invalidate-host-b");

        let guard_a = AgyUsageProbeGuard::begin(host_a.clone(), 10_000)
            .ok_or("expected initial host_a guard")?;
        guard_a.finish(true, None, 10_000);
        let guard_b = AgyUsageProbeGuard::begin(host_b.clone(), 10_000)
            .ok_or("expected initial host_b guard")?;
        guard_b.finish(true, None, 10_000);

        assert!(AgyUsageProbeGuard::begin(host_a.clone(), 10_010).is_none());
        assert!(AgyUsageProbeGuard::begin(host_b.clone(), 10_010).is_none());

        invalidate_agy_usage_cache_for_host(&host_a);
        let reprobe_a = AgyUsageProbeGuard::begin(host_a.clone(), 10_010)
            .ok_or("expected host_a reprobe after targeted invalidation")?;
        assert!(AgyUsageProbeGuard::begin(host_b.clone(), 10_010).is_none());
        reprobe_a.finish(true, None, 10_010);

        assert!(AgyUsageProbeGuard::begin(host_a.clone(), 10_020).is_none());
        invalidate_all_agy_usage_caches();
        let all_a = AgyUsageProbeGuard::begin(host_a, 10_020)
            .ok_or("expected host_a reprobe after global invalidation")?;
        let all_b = AgyUsageProbeGuard::begin(host_b, 10_020)
            .ok_or("expected host_b reprobe after global invalidation")?;
        drop(all_a);
        drop(all_b);
        Ok(())
    }
}
