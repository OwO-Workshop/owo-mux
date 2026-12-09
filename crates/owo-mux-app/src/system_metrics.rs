use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use owo_mux_core::{
    AgentContextSnapshot, AgentUsageMetrics, AgyQuotaSnapshot, AgySessionContext,
    AgyUsageThrottleCache, AuditLogReadOutcome, CoreError, CpuMetrics, CpuTicksSample,
    DEFAULT_TOP_MEMORY_PROCESS_LIMIT, DailyAuditStatus, DetectedAgentKind, HostId, QuotaProvider,
    RemoteHostConfig, RepoSlug, SYSTEM_MONITOR_INITIAL_CPU_SAMPLE_MS, SystemMetricsSnapshot,
    UsageCacheState, audit_log_candidate_slugs, build_remote_daily_audit_script,
    build_remote_daily_audit_script_for_cwd, build_remote_metrics_collection_script_with_agy_mode,
    build_remote_usage_cache_script_for_agent, build_remote_usage_cache_script_for_provider,
    build_ssh_multiplexed_command_args, collect_codex_ps_tree_pids, compute_cpu_metrics,
    current_epoch_ms,
    days_since_epoch_to_civil_date, expand_tilde_path_with_home,
    extract_agy_conversation_id_from_ps_tree, extract_claude_session_id_from_ps_tree,
    extract_codex_rollout_path_from_lsof, extract_codex_session_id_from_ps_tree,
    is_valid_civil_date, load_agy_agent_context_from_home_with_conversation,
    load_agy_session_context_from_home, load_claude_context_from_transcript_path,
    load_claude_hook_telemetry_from_home, load_claude_session_context_from_home,
    load_claude_transcript_tail_from_home, load_codex_session_telemetry_from_home_with_session,
    load_codex_session_telemetry_from_rollout_path,
    load_gemini_cli_session_context_from_home, load_grok_session_context_from_home,
    load_usage_cache_from_env,
    parse_agy_usage_pools_json, parse_collected_metrics_output_with_agy,
    parse_collected_usage_and_context_output, parse_daily_audit_log, parse_df_storage,
    parse_ps_memory_by_process, parse_remote_daily_audit_output, parse_top_cpu_usage,
    read_local_audit_log_from_env, resolve_owo_home_from_env, usage_cache_candidate_paths_with_env,
    usage_toml_cache_candidate_paths_with_env,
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

/// Per-session descriptor passed to E-core background status-bar probes so local and remote
/// readers resolve per-pane `agy` UUIDs and agent-specific structured stores (`codex`, `claude`, `gemini`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProbeTarget {
    /// Detected coding agent running in the session.
    pub agent: DetectedAgentKind,
    /// Active working directory of the session.
    pub cwd: String,
    /// Optional local OwO Mux session numeric ID (`OWO_MUX_SESSION_ID`) for structured Claude hook/statusLine lookup.
    pub owo_session_id: Option<u64>,
    /// Optional local pane shell PID (`tmux #{pane_pid}`) for per-pane `--conversation=<UUID>` argv inspection.
    pub pane_pid: Option<u32>,
    /// Optional validated `tmux` pane identifier (for example `"%17"`) for remote SSH per-pane argv inspection.
    pub tmux_pane_id: Option<String>,
}

/// Provider-isolated plan quota result collected for a single `(HostId, QuotaProvider)`.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderQuotaResult {
    /// Claude `usage.txt` cache reading (`QuotaProvider::Claude`); never falls back to `agy`.
    Claude(UsageCacheState),
    /// Antigravity multi-pool `agy usage --json` snapshot (`QuotaProvider::Antigravity`); never overridden by `usage.txt`.
    Antigravity(Option<AgyQuotaSnapshot>),
    /// Codex CLI structured `rollout-*.jsonl` `rate_limits.primary`/`secondary` quota (`QuotaProvider::Codex`).
    Codex(UsageCacheState),
    /// Non-plan provider (no subscription plan quota fetched).
    None,
}

/// Result of a `⌘R` full Host refresh collecting CPU/RAM/Disk plus isolated provider quota payloads
/// and active-session structured context telemetry.
#[derive(Debug, Clone, PartialEq)]
pub struct FullRefreshMetricsResult {
    /// Latest CPU/RAM/Disk system snapshot (`agent_usage` reflects Claude `usage.txt` only).
    pub snapshot: SystemMetricsSnapshot,
    /// Isolated Claude `usage.txt` reading when `collect_usage` was enabled.
    pub claude_usage: Option<UsageCacheState>,
    /// Isolated Antigravity multi-pool quota snapshot when `collect_usage` was enabled.
    pub agy_quota: Option<AgyQuotaSnapshot>,
    /// Isolated Codex `rollout-*.jsonl` rate-limit reading when the active session runs Codex.
    pub codex_usage: Option<UsageCacheState>,
    /// Structured read-only context snapshot (`agy`, `codex`, `claude`, or `gemini`) for the active session.
    pub agent_context: Option<AgentContextSnapshot>,
}

/// Collects live CPU/RAM/Disk `SystemMetricsSnapshot` plus optional Claude `usage.txt` and `agy` session context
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
    let provider = if active_agy_cwd.is_some() {
        QuotaProvider::Antigravity
    } else if collect_usage {
        QuotaProvider::Claude
    } else {
        QuotaProvider::None
    };
    let (snapshot, _quota, agy_context) = collect_status_bar_metrics_for_host_and_provider(
        target,
        previous_cpu_ticks,
        provider,
        collect_usage,
        active_agy_cwd,
        explicit_usage_override,
    )?;
    Ok((snapshot, agy_context))
}

/// Collects live CPU/RAM/Disk `SystemMetricsSnapshot`, strictly provider-isolated plan quota for `provider`,
/// and optional direct `agy` session context on Apple Silicon E-cores (`ThreadQosClass::Utility`).
pub fn collect_status_bar_metrics_for_host_and_provider(
    target: &MetricsHostTarget,
    previous_cpu_ticks: Option<&CpuTicksSample>,
    provider: QuotaProvider,
    collect_usage: bool,
    active_agy_cwd: Option<&str>,
    explicit_usage_override: Option<&str>,
) -> Result<
    (
        SystemMetricsSnapshot,
        ProviderQuotaResult,
        Option<AgySessionContext>,
    ),
    CoreError,
> {
    let _qos = ScopedThreadQos::new(ThreadQosClass::Utility);
    let now_epoch_secs = current_epoch_secs();
    match target {
        MetricsHostTarget::Local { host_id } => {
            let collect_claude = collect_usage && provider == QuotaProvider::Claude;
            let snapshot = collect_local_metrics_with_options(
                host_id.clone(),
                previous_cpu_ticks,
                explicit_usage_override,
                collect_claude,
            )?;
            let agy_quota = if collect_usage && provider == QuotaProvider::Antigravity {
                collect_local_agy_quota(host_id, now_epoch_secs)
            } else {
                None
            };
            let quota = if collect_usage {
                resolve_provider_quota_isolated(provider, snapshot.agent_usage.clone(), agy_quota)
            } else {
                ProviderQuotaResult::None
            };
            let agy_context = read_local_agy_session_context(active_agy_cwd);
            Ok((snapshot, quota, agy_context))
        }
        MetricsHostTarget::RemoteSsh {
            host_id,
            ssh_alias,
            remote_config,
        } => {
            let collect_claude = collect_usage && provider == QuotaProvider::Claude;
            let collect_agy = collect_usage && provider == QuotaProvider::Antigravity;
            let (snapshot, agy_quota) = collect_remote_metrics_and_agy_quota(
                host_id.clone(),
                ssh_alias,
                remote_config.as_deref(),
                previous_cpu_ticks,
                collect_claude,
                collect_agy,
            )?;
            let quota = if collect_usage {
                resolve_provider_quota_isolated(provider, snapshot.agent_usage.clone(), agy_quota)
            } else {
                ProviderQuotaResult::None
            };
            let agy_context = if active_agy_cwd.is_some() {
                let (_, _, ctx) = collect_provider_usage_and_agy_context_for_host(
                    target,
                    QuotaProvider::Antigravity,
                    false,
                    active_agy_cwd,
                    explicit_usage_override,
                )?;
                ctx
            } else {
                None
            };
            Ok((snapshot, quota, agy_context))
        }
    }
}

/// Collects live CPU/RAM/Disk `SystemMetricsSnapshot`, strictly provider-isolated plan quota for `provider`,
/// and agent-aware structured context (`agy` per-pane UUID, `codex`, `claude`, `gemini`) on Apple Silicon E-cores (`ThreadQosClass::Utility`).
pub fn collect_status_bar_metrics_for_host_and_agent(
    target: &MetricsHostTarget,
    previous_cpu_ticks: Option<&CpuTicksSample>,
    provider: QuotaProvider,
    collect_usage: bool,
    agent_target: Option<&AgentProbeTarget>,
    explicit_usage_override: Option<&str>,
) -> Result<
    (
        SystemMetricsSnapshot,
        ProviderQuotaResult,
        Option<AgentContextSnapshot>,
    ),
    CoreError,
> {
    let _qos = ScopedThreadQos::new(ThreadQosClass::Utility);
    let now_epoch_secs = current_epoch_secs();
    match target {
        MetricsHostTarget::Local { host_id } => {
            let collect_claude = collect_usage && provider == QuotaProvider::Claude;
            let snapshot = collect_local_metrics_with_options(
                host_id.clone(),
                previous_cpu_ticks,
                explicit_usage_override,
                collect_claude,
            )?;
            let agy_quota = if collect_usage && provider == QuotaProvider::Antigravity {
                collect_local_agy_quota(host_id, now_epoch_secs)
            } else {
                None
            };
            let (agent_context, structured_usage) = agent_target
                .map(|probe| read_local_agent_context_and_codex_quota(probe, now_epoch_secs))
                .unwrap_or((None, None));
            let is_claude_probe =
                agent_target.is_some_and(|probe| probe.agent == DetectedAgentKind::ClaudeCode);
            let is_codex_probe =
                agent_target.is_some_and(|probe| probe.agent == DetectedAgentKind::Codex);
            let claude_usage = if is_claude_probe {
                merge_claude_usage_with_hook(snapshot.agent_usage.clone(), structured_usage.clone())
            } else {
                snapshot.agent_usage.clone()
            };
            let codex_usage = is_codex_probe.then_some(structured_usage).flatten();
            let quota = if collect_usage {
                resolve_provider_quota_isolated_with_codex(
                    provider,
                    claude_usage,
                    agy_quota,
                    codex_usage,
                )
            } else {
                ProviderQuotaResult::None
            };
            Ok((snapshot, quota, agent_context))
        }
        MetricsHostTarget::RemoteSsh {
            host_id,
            ssh_alias,
            remote_config,
        } => {
            let collect_claude = collect_usage && provider == QuotaProvider::Claude;
            let collect_agy = collect_usage && provider == QuotaProvider::Antigravity;
            let (snapshot, agy_quota) = collect_remote_metrics_and_agy_quota(
                host_id.clone(),
                ssh_alias,
                remote_config.as_deref(),
                previous_cpu_ticks,
                collect_claude,
                collect_agy,
            )?;
            let (codex_usage, agent_context) = if let Some(probe) = agent_target {
                let (remote_quota, _, ctx) = collect_provider_usage_and_agent_context_for_host(
                    target,
                    if probe.agent == DetectedAgentKind::Codex && collect_usage {
                        QuotaProvider::Codex
                    } else {
                        QuotaProvider::None
                    },
                    probe.agent == DetectedAgentKind::Codex && collect_usage,
                    Some(probe),
                    explicit_usage_override,
                )?;
                let codex_metrics = match remote_quota {
                    ProviderQuotaResult::Codex(UsageCacheState::Available(metrics)) => {
                        Some(metrics)
                    }
                    _ => None,
                };
                (codex_metrics, ctx)
            } else {
                (None, None)
            };
            let quota = if collect_usage {
                resolve_provider_quota_isolated_with_codex(
                    provider,
                    snapshot.agent_usage.clone(),
                    agy_quota,
                    codex_usage,
                )
            } else {
                ProviderQuotaResult::None
            };
            Ok((snapshot, quota, agent_context))
        }
    }
}

/// Collects a full `⌘R` Host refresh returning CPU/RAM/Disk plus strictly separated Claude, Antigravity,
/// and Codex quota caches and active-session structured context telemetry.
pub fn collect_full_refresh_metrics_for_host(
    target: &MetricsHostTarget,
    previous_cpu_ticks: Option<&CpuTicksSample>,
    collect_usage: bool,
    agent_target: Option<&AgentProbeTarget>,
    explicit_usage_override: Option<&str>,
) -> Result<FullRefreshMetricsResult, CoreError> {
    let _qos = ScopedThreadQos::new(ThreadQosClass::Utility);
    let now_epoch_secs = current_epoch_secs();
    match target {
        MetricsHostTarget::Local { host_id } => {
            let snapshot = collect_local_metrics_with_options(
                host_id.clone(),
                previous_cpu_ticks,
                explicit_usage_override,
                collect_usage,
            )?;
            let (agent_context, structured_usage) = agent_target
                .map(|probe| read_local_agent_context_and_codex_quota(probe, now_epoch_secs))
                .unwrap_or((None, None));
            let claude_usage = collect_usage.then(|| {
                if agent_target.is_some_and(|p| p.agent == DetectedAgentKind::ClaudeCode) {
                    merge_claude_usage_with_hook(
                        snapshot.agent_usage.clone(),
                        structured_usage.clone(),
                    )
                } else {
                    snapshot.agent_usage.clone()
                }
            });
            let agy_quota = if collect_usage {
                collect_local_agy_quota(host_id, now_epoch_secs)
            } else {
                None
            };
            let codex_usage = (collect_usage
                && agent_target.is_some_and(|p| p.agent == DetectedAgentKind::Codex))
            .then(|| structured_usage.map_or(UsageCacheState::Missing, UsageCacheState::Available));
            Ok(FullRefreshMetricsResult {
                snapshot,
                claude_usage,
                agy_quota,
                codex_usage,
                agent_context,
            })
        }
        MetricsHostTarget::RemoteSsh {
            host_id,
            ssh_alias,
            remote_config,
        } => {
            let (snapshot, agy_quota) = collect_remote_metrics_and_agy_quota(
                host_id.clone(),
                ssh_alias,
                remote_config.as_deref(),
                previous_cpu_ticks,
                collect_usage,
                collect_usage,
            )?;
            let claude_usage = collect_usage.then(|| snapshot.agent_usage.clone());
            let (codex_usage, agent_context) = if let Some(probe) = agent_target {
                let want_codex = collect_usage && probe.agent == DetectedAgentKind::Codex;
                match collect_provider_usage_and_agent_context_for_host(
                    target,
                    if want_codex {
                        QuotaProvider::Codex
                    } else {
                        QuotaProvider::None
                    },
                    want_codex,
                    Some(probe),
                    explicit_usage_override,
                ) {
                    Ok((quota, _, ctx)) => {
                        let codex_state = match quota {
                            ProviderQuotaResult::Codex(state) if want_codex => Some(state),
                            _ => None,
                        };
                        (codex_state, ctx)
                    }
                    Err(_) => (None, None),
                }
            } else {
                (None, None)
            };
            Ok(FullRefreshMetricsResult {
                snapshot,
                claude_usage,
                agy_quota,
                codex_usage,
                agent_context,
            })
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

    /// Finalizes the probe slot with a multi-pool `AgyQuotaSnapshot`, recording a cooldown attempt only when `agy_attempted` is `true`.
    fn finish_snapshot(
        mut self,
        agy_attempted: bool,
        snapshot: Option<AgyQuotaSnapshot>,
        local_now_epoch_secs: i64,
    ) {
        self.finished = true;
        let mut cache = agy_usage_throttle_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.finish_probe_snapshot(&self.host_id, agy_attempted, snapshot, local_now_epoch_secs);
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

/// Returns the cached multi-pool `AgyQuotaSnapshot` for `host_id`, if any has been collected.
fn cached_agy_quota_for_host(host_id: &HostId) -> Option<AgyQuotaSnapshot> {
    let cache = agy_usage_throttle_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.cached_snapshot(host_id).cloned()
}

/// Clears the 60 s `agy usage --json` cooldown for `host_id` so an explicit refresh probes immediately.
pub fn invalidate_agy_usage_cache_for_host(host_id: &HostId) {
    let mut cache = agy_usage_throttle_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.clear_host_cooldown(host_id);
}

/// Clears the 60 s `agy usage --json` cooldown across every Host so an explicit `⌘R` refresh probes immediately.
pub fn invalidate_all_agy_usage_caches() {
    let mut cache = agy_usage_throttle_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.clear_all_cooldowns();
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

/// Fast passive check returning `true` only when at least one local `$OWO_HOME/cache/usage.{toml,txt}` candidate exists on disk.
pub(crate) fn local_usage_cache_file_present(explicit_override: Option<&str>) -> bool {
    let Some((owo_home, home_path, explicit)) = resolve_local_usage_env(explicit_override) else {
        return false;
    };
    usage_toml_cache_candidate_paths_with_env(
        owo_home.as_deref(),
        &home_path,
        explicit.as_deref(),
    )
    .iter()
    .chain(
        usage_cache_candidate_paths_with_env(owo_home.as_deref(), &home_path, explicit.as_deref())
            .iter(),
    )
    .any(|path| std::fs::symlink_metadata(path).is_ok())
}

/// Merges a cached Claude usage file reading with live local Claude `statusLine` hook `rate_limits`,
/// preferring `live` when the file cache is missing/unreadable or strictly older than `live`.
fn merge_claude_usage_with_hook(
    cache_state: UsageCacheState,
    live: Option<AgentUsageMetrics>,
) -> UsageCacheState {
    match (cache_state, live) {
        (UsageCacheState::Available(cached), Some(live)) if live.epoch_secs > cached.epoch_secs => {
            UsageCacheState::Available(live)
        }
        (UsageCacheState::Available(cached), _) => UsageCacheState::Available(cached),
        (_, Some(live)) => UsageCacheState::Available(live),
        (other, None) => other,
    }
}

/// Reads and parses the local `$OWO_HOME` agent usage cache via `load_usage_cache_from_env` (`RULE-027`).
fn read_local_usage_cache(explicit_override: Option<&str>) -> UsageCacheState {
    let Some((owo_home, home_path, explicit)) = resolve_local_usage_env(explicit_override) else {
        return UsageCacheState::Missing;
    };
    load_usage_cache_from_env(owo_home.as_deref(), &home_path, explicit.as_deref())
}

/// Selects strictly the requested provider's quota payload without ever bleeding across providers (`RULE-027`).
fn resolve_provider_quota_isolated(
    provider: QuotaProvider,
    claude_file_usage: UsageCacheState,
    agy_quota: Option<AgyQuotaSnapshot>,
) -> ProviderQuotaResult {
    resolve_provider_quota_isolated_with_codex(provider, claude_file_usage, agy_quota, None)
}

/// Selects strictly the requested provider's quota payload (including isolated Codex rollout rate limits)
/// without ever bleeding quota across providers (`RULE-027`).
fn resolve_provider_quota_isolated_with_codex(
    provider: QuotaProvider,
    claude_file_usage: UsageCacheState,
    agy_quota: Option<AgyQuotaSnapshot>,
    codex_usage: Option<AgentUsageMetrics>,
) -> ProviderQuotaResult {
    match provider {
        QuotaProvider::Claude => ProviderQuotaResult::Claude(claude_file_usage),
        QuotaProvider::Antigravity => ProviderQuotaResult::Antigravity(agy_quota),
        QuotaProvider::Codex => match codex_usage {
            Some(metrics) => ProviderQuotaResult::Codex(UsageCacheState::Available(metrics)),
            None => ProviderQuotaResult::None,
        },
        QuotaProvider::None => ProviderQuotaResult::None,
    }
}

/// Collects local Antigravity multi-pool quota via throttled `agy usage --json` (`RULE-027`).
///
/// Strictly isolated to `QuotaProvider::Antigravity`: never reads or falls back to Claude `usage.txt`.
fn collect_local_agy_quota(host_id: &HostId, now_epoch_secs: i64) -> Option<AgyQuotaSnapshot> {
    if let Some(guard) = AgyUsageProbeGuard::begin(host_id.clone(), now_epoch_secs) {
        let parsed = resolve_local_agy_binary()
            .and_then(|binary| run_local_command_path(&binary, &["usage", "--json"]))
            .and_then(|stdout| parse_agy_usage_pools_json(&stdout, now_epoch_secs));
        guard.finish_snapshot(true, parsed.clone(), current_epoch_secs());
        if let Some(fresh) = parsed {
            return Some(fresh);
        }
    }
    cached_agy_quota_for_host(host_id)
}

/// Reconciles a remote `===AGY_USAGE===` multi-pool probe with the per-Host 60 s Antigravity throttle cache (`RULE-027`).
///
/// Strictly isolated to `QuotaProvider::Antigravity`: never reads or gets overridden by Claude `usage.txt`.
fn resolve_remote_agy_quota_with_cache(
    host_id: &HostId,
    agy_usage_attempted: bool,
    agy_quota: Option<AgyQuotaSnapshot>,
    probe_guard: Option<AgyUsageProbeGuard>,
    local_now_epoch_secs: i64,
) -> Option<AgyQuotaSnapshot> {
    if let Some(guard) = probe_guard {
        guard.finish_snapshot(agy_usage_attempted, agy_quota.clone(), local_now_epoch_secs);
    }
    if let Some(fresh) = agy_quota {
        return Some(fresh);
    }
    cached_agy_quota_for_host(host_id)
}

/// Reads local `agy` session transcript context for `active_cwd` under `$HOME`, if present.
pub(crate) fn read_local_agy_session_context(
    active_cwd: Option<&str>,
) -> Option<AgySessionContext> {
    let cwd = active_cwd?.trim();
    if cwd.is_empty() {
        return None;
    }
    let home = std::env::var("HOME")
        .ok()
        .filter(|home| !home.trim().is_empty())?;
    load_agy_session_context_from_home(Path::new(&home), cwd)
}

/// Bytes of a bound Claude transcript's tail that Copy as Markdown searches for a selection's source (#375).
const CLAUDE_COPY_TRANSCRIPT_TAIL_BYTES: usize = 4 << 20;

/// Reads the tail of the transcript a local Claude Code pane is bound to by `--session-id` (#341), for Copy as
/// Markdown; `None` for other agents or an unbound pane. Runs `ps`, so call it off the main thread (`RULE-027`).
pub(crate) fn read_local_claude_transcript_tail(target: &AgentProbeTarget) -> Option<String> {
    if target.agent != DetectedAgentKind::ClaudeCode {
        return None;
    }
    let home = std::env::var("HOME")
        .ok()
        .filter(|home| !home.trim().is_empty())?;
    let home_path = Path::new(&home);
    let hook_state = target
        .owo_session_id
        .and_then(|id| load_claude_hook_telemetry_from_home(home_path, id));
    if let Some(session_id) = hook_state
        .as_ref()
        .and_then(|state| state.claude_session_id.as_deref())
        && let Some(tail) = load_claude_transcript_tail_from_home(
            home_path,
            target.cwd.trim(),
            session_id,
            CLAUDE_COPY_TRANSCRIPT_TAIL_BYTES,
        )
    {
        return Some(tail);
    }
    let session_id =
        resolve_local_pane_session_id(target.pane_pid, extract_claude_session_id_from_ps_tree)?;
    load_claude_transcript_tail_from_home(
        home_path,
        target.cwd.trim(),
        &session_id,
        CLAUDE_COPY_TRANSCRIPT_TAIL_BYTES,
    )
}

/// Resolves a local pane's session id (agy `--conversation=<UUID>`, Claude `--session-id <UUID>`) from its
/// process subtree via `ps -axo pid=,ppid=,args=` and `extract_from_ps_tree`.
fn resolve_local_pane_session_id(
    pane_pid: Option<u32>,
    extract_from_ps_tree: fn(&str, u32) -> Option<String>,
) -> Option<String> {
    let pid = pane_pid.filter(|&id| id > 0)?;
    let ps_output = run_local_command("ps", &["-axo", "pid=,ppid=,args="])?;
    extract_from_ps_tree(&ps_output, pid)
}

/// Resolves a local Codex pane's bound rollout path (via open `rollout-*.jsonl` FD in `lsof`) and
/// optional `codex resume <UUID>` session id from its `ps` subtree.
fn resolve_local_codex_pane_binding(pane_pid: Option<u32>) -> (Option<PathBuf>, Option<String>) {
    let Some(pid) = pane_pid.filter(|&id| id > 0) else {
        return (None, None);
    };
    let Some(ps_output) = run_local_command("ps", &["-axo", "pid=,ppid=,args="]) else {
        return (None, None);
    };
    let session_id = extract_codex_session_id_from_ps_tree(&ps_output, pid);
    let pids = collect_codex_ps_tree_pids(&ps_output, pid);
    let rollout_path = if pids.is_empty() {
        None
    } else {
        let pid_arg = pids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        // `-nP` skips DNS/port lookups on active HTTPS sockets; accept non-empty stdout even on exit 1
        // because `lsof` exits 1 whenever any PID in `-p` exited between `ps` and `lsof`.
        Command::new("lsof")
            .args(["-nP", "-w", "-Fn", "-p", &pid_arg])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|out| !out.stdout.is_empty())
            .and_then(|out| {
                let text = String::from_utf8_lossy(&out.stdout);
                extract_codex_rollout_path_from_lsof(&text)
            })
    };
    (rollout_path, session_id)
}

/// Reads local structured read-only context telemetry (and Codex 5h/7d rate limits) for `target`
/// under `$HOME` on the current E-core utility thread (`RULE-027`).
pub(crate) fn read_local_agent_context_and_codex_quota(
    target: &AgentProbeTarget,
    now_epoch_secs: i64,
) -> (Option<AgentContextSnapshot>, Option<AgentUsageMetrics>) {
    let cwd = target.cwd.trim();
    if cwd.is_empty() {
        return (None, None);
    }
    let Some(home) = std::env::var("HOME")
        .ok()
        .filter(|home| !home.trim().is_empty())
    else {
        return (None, None);
    };
    let home_path = Path::new(&home);
    match target.agent {
        DetectedAgentKind::GeminiAntigravity => {
            let explicit_cid = resolve_local_pane_session_id(
                target.pane_pid,
                extract_agy_conversation_id_from_ps_tree,
            );
            let ctx = load_agy_agent_context_from_home_with_conversation(
                home_path,
                cwd,
                explicit_cid.as_deref(),
            );
            (ctx, None)
        }
        DetectedAgentKind::Codex => {
            let (bound_rollout, explicit_sid) = resolve_local_codex_pane_binding(target.pane_pid);
            let codex = bound_rollout
                .as_deref()
                .and_then(load_codex_session_telemetry_from_rollout_path)
                .or_else(|| {
                    load_codex_session_telemetry_from_home_with_session(
                        home_path,
                        cwd,
                        explicit_sid.as_deref(),
                    )
                });
            let Some(mut codex) = codex else {
                return (None, None);
            };
            if let Some(ctx) = codex.context.as_mut()
                && ctx.agent_session_id.is_none()
            {
                ctx.agent_session_id = explicit_sid;
            }
            let usage = codex.to_usage_metrics(now_epoch_secs);
            (codex.context, usage)
        }
        DetectedAgentKind::ClaudeCode => {
            let hook_state = target
                .owo_session_id
                .and_then(|id| load_claude_hook_telemetry_from_home(home_path, id));
            let claude_usage = hook_state
                .as_ref()
                .and_then(|state| state.to_usage_metrics(now_epoch_secs));
            let resolved_sid = hook_state
                .as_ref()
                .and_then(|state| state.claude_session_id.clone())
                .or_else(|| {
                    resolve_local_pane_session_id(
                        target.pane_pid,
                        extract_claude_session_id_from_ps_tree,
                    )
                });
            let mut ctx = hook_state
                .as_ref()
                .and_then(|state| state.context.clone())
                .or_else(|| {
                    hook_state
                        .as_ref()
                        .and_then(|state| state.transcript_path.as_deref())
                        .and_then(load_claude_context_from_transcript_path)
                })
                .or_else(|| {
                    load_claude_session_context_from_home(home_path, cwd, resolved_sid.as_deref())
                });
            if let Some(snapshot) = ctx.as_mut()
                && snapshot.agent_session_id.is_none()
            {
                snapshot.agent_session_id = resolved_sid;
            }
            (ctx, claude_usage)
        }
        DetectedAgentKind::GeminiCli => (
            load_gemini_cli_session_context_from_home(home_path, cwd),
            None,
        ),
        DetectedAgentKind::Grok => {
            let grok_home = std::env::var("GROK_HOME").ok();
            (
                load_grok_session_context_from_home(home_path, grok_home.as_deref(), cwd),
                None,
            )
        }
        DetectedAgentKind::Kimi | DetectedAgentKind::OpenCli | DetectedAgentKind::Shell => {
            (None, None)
        }
    }
}

/// Collects strictly provider-isolated plan quota, Host wall-clock epoch, and agent-specific structured
/// context (`agy` per-pane UUID, `codex`, `claude`, `gemini`) on Apple Silicon E-cores (`ThreadQosClass::Utility`).
pub fn collect_provider_usage_and_agent_context_for_host(
    target: &MetricsHostTarget,
    provider: QuotaProvider,
    collect_usage: bool,
    agent_target: Option<&AgentProbeTarget>,
    explicit_override: Option<&str>,
) -> Result<(ProviderQuotaResult, i64, Option<AgentContextSnapshot>), CoreError> {
    let _qos = ScopedThreadQos::new(ThreadQosClass::Utility);
    let now_epoch_secs = current_epoch_secs();
    match target {
        MetricsHostTarget::Local { host_id } => {
            let (agent_context, structured_usage) = agent_target
                .map(|probe| read_local_agent_context_and_codex_quota(probe, now_epoch_secs))
                .unwrap_or((None, None));
            let quota = if !collect_usage {
                ProviderQuotaResult::None
            } else {
                match provider {
                    QuotaProvider::Claude => {
                        let cache_state = read_local_usage_cache(explicit_override);
                        let claude_live = agent_target
                            .is_some_and(|p| p.agent == DetectedAgentKind::ClaudeCode)
                            .then_some(structured_usage)
                            .flatten();
                        ProviderQuotaResult::Claude(merge_claude_usage_with_hook(
                            cache_state,
                            claude_live,
                        ))
                    }
                    QuotaProvider::Antigravity => ProviderQuotaResult::Antigravity(
                        collect_local_agy_quota(host_id, now_epoch_secs),
                    ),
                    QuotaProvider::Codex => {
                        let codex_live = agent_target
                            .is_some_and(|p| p.agent == DetectedAgentKind::Codex)
                            .then_some(structured_usage)
                            .flatten();
                        ProviderQuotaResult::Codex(
                            codex_live.map_or(UsageCacheState::Missing, UsageCacheState::Available),
                        )
                    }
                    QuotaProvider::None => ProviderQuotaResult::None,
                }
            };
            Ok((quota, now_epoch_secs, agent_context))
        }
        MetricsHostTarget::RemoteSsh {
            host_id,
            ssh_alias,
            remote_config,
        } => {
            let effective_agent = agent_target.map(|t| t.agent).unwrap_or(match provider {
                QuotaProvider::Claude => DetectedAgentKind::ClaudeCode,
                QuotaProvider::Antigravity => DetectedAgentKind::GeminiAntigravity,
                QuotaProvider::Codex => DetectedAgentKind::Codex,
                QuotaProvider::None => DetectedAgentKind::Shell,
            });
            let active_cwd = agent_target
                .map(|t| t.cwd.as_str())
                .map(str::trim)
                .filter(|dir| !dir.is_empty());
            let want_agy_usage = collect_usage && provider == QuotaProvider::Antigravity;
            let want_claude_usage = collect_usage && provider == QuotaProvider::Claude;
            let want_codex_usage = collect_usage && provider == QuotaProvider::Codex;
            let want_context = active_cwd.is_some()
                && matches!(
                    effective_agent,
                    DetectedAgentKind::GeminiAntigravity
                        | DetectedAgentKind::Codex
                        | DetectedAgentKind::ClaudeCode
                        | DetectedAgentKind::GeminiCli
                        | DetectedAgentKind::Grok
                );
            if !want_agy_usage && !want_claude_usage && !want_codex_usage && !want_context {
                return Ok((ProviderQuotaResult::None, now_epoch_secs, None));
            }
            let probe_guard = if want_agy_usage {
                AgyUsageProbeGuard::begin(host_id.clone(), now_epoch_secs)
            } else {
                None
            };
            let tmux_pane_id = agent_target.and_then(|t| t.tmux_pane_id.as_deref());
            let tmux_socket = remote_config
                .as_deref()
                .and_then(|cfg| cfg.tmux_socket.as_deref());
            let script = build_remote_usage_cache_script_for_agent(
                effective_agent,
                active_cwd,
                tmux_pane_id,
                tmux_socket,
                collect_usage,
                probe_guard.is_some(),
            );
            let stdout = run_remote_ssh_script(
                "collect_provider_usage_and_agent_context_for_host",
                ssh_alias,
                remote_config.as_deref(),
                &script,
            )?;
            let probe = parse_collected_usage_and_context_output(&stdout, now_epoch_secs);
            let agent_context = match effective_agent {
                DetectedAgentKind::GeminiAntigravity => {
                    probe.agy_context.map(|ctx| ctx.to_agent_context_snapshot())
                }
                DetectedAgentKind::Codex => probe
                    .codex_telemetry
                    .as_ref()
                    .and_then(|t| t.context.clone()),
                DetectedAgentKind::ClaudeCode => probe.claude_context,
                DetectedAgentKind::GeminiCli => probe.gemini_context,
                DetectedAgentKind::Grok => probe.grok_context,
                DetectedAgentKind::Kimi | DetectedAgentKind::OpenCli | DetectedAgentKind::Shell => {
                    None
                }
            };
            let quota = if !collect_usage {
                ProviderQuotaResult::None
            } else {
                match provider {
                    QuotaProvider::Claude => ProviderQuotaResult::Claude(probe.usage_cache),
                    QuotaProvider::Antigravity => {
                        let resolved = resolve_remote_agy_quota_with_cache(
                            host_id,
                            probe.agy_usage_attempted,
                            probe.agy_quota,
                            probe_guard,
                            current_epoch_secs(),
                        );
                        ProviderQuotaResult::Antigravity(resolved)
                    }
                    QuotaProvider::Codex => {
                        let codex_state = probe
                            .codex_telemetry
                            .and_then(|tel| tel.to_usage_metrics(probe.epoch_secs))
                            .map_or(UsageCacheState::Missing, UsageCacheState::Available);
                        ProviderQuotaResult::Codex(codex_state)
                    }
                    QuotaProvider::None => ProviderQuotaResult::None,
                }
            };
            Ok((quota, probe.epoch_secs, agent_context))
        }
    }
}

/// Result of probing a local or remote Host's `$OWO_HOME/audits/` log for the active repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyAuditProbeResult {
    /// Display label for the linked repository (`owner/repo` or local git root basename).
    pub repo_label: String,
    /// Calendar date `(year, month, day)` evaluated on the target Host (for midnight rollover checks).
    pub evaluated_today_ymd: (i32, u32, u32),
    /// Evaluated audit status, or `None` when `$OWO_HOME/audits/` is absent or unreadable.
    pub status: Option<DailyAuditStatus>,
}

/// Maximum ancestor directory hops walked while locating a local `.git` marker from a Session CWD.
const MAX_LOCAL_GIT_ANCESTOR_HOPS: usize = 64;

/// Returns the local Host's current calendar date `(year, month, day)` in the local timezone,
/// falling back to UTC civil date if `localtime_r` is unavailable.
pub fn local_today_ymd() -> (i32, u32, u32) {
    let epoch_secs = current_epoch_secs();
    #[cfg(unix)]
    if let Some(ymd) = unix_local_ymd(epoch_secs) {
        return ymd;
    }
    days_since_epoch_to_civil_date(epoch_secs.div_euclid(86_400))
}

#[cfg(unix)]
fn unix_local_ymd(epoch_secs: i64) -> Option<(i32, u32, u32)> {
    use std::ffi::{c_char, c_int, c_long};
    use std::ptr;

    #[repr(C)]
    struct PosixTm {
        tm_sec: c_int,
        tm_min: c_int,
        tm_hour: c_int,
        tm_mday: c_int,
        tm_mon: c_int,
        tm_year: c_int,
        tm_wday: c_int,
        tm_yday: c_int,
        tm_isdst: c_int,
        tm_gmtoff: c_long,
        tm_zone: *const c_char,
    }

    unsafe extern "C" {
        fn localtime_r(timep: *const i64, result: *mut PosixTm) -> *mut PosixTm;
    }

    let mut out = PosixTm {
        tm_sec: 0,
        tm_min: 0,
        tm_hour: 0,
        tm_mday: 0,
        tm_mon: 0,
        tm_year: 0,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
        tm_gmtoff: 0,
        tm_zone: ptr::null(),
    };
    let res = unsafe { localtime_r(&epoch_secs, &mut out) };
    if res.is_null() {
        return None;
    }
    let year = out.tm_year.checked_add(1900)?;
    let month = u32::try_from(out.tm_mon.checked_add(1)?).ok()?;
    let day = u32::try_from(out.tm_mday).ok()?;
    is_valid_civil_date(year, month, day).then_some((year, month, day))
}

/// Walks upward from `start_dir` for `.git` and returns the enclosing repository root's basename.
fn find_local_git_root_name(start_dir: &str) -> Option<String> {
    let trimmed = start_dir.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut current = Path::new(trimmed);
    for _ in 0..MAX_LOCAL_GIT_ANCESTOR_HOPS {
        if current.join(".git").exists() {
            return current
                .file_name()
                .and_then(OsStr::to_str)
                .map(ToString::to_string);
        }
        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent;
    }
    None
}

/// Maps an `AuditLogReadOutcome` + Host calendar date into an optional `DailyAuditStatus`.
fn evaluate_audit_outcome(
    outcome: AuditLogReadOutcome,
    today_ymd: (i32, u32, u32),
) -> Option<DailyAuditStatus> {
    match outcome {
        AuditLogReadOutcome::Present(markdown) => {
            Some(parse_daily_audit_log(Some(&markdown), today_ymd))
        }
        AuditLogReadOutcome::Missing => Some(parse_daily_audit_log(None, today_ymd)),
        AuditLogReadOutcome::NoAuditsDir | AuditLogReadOutcome::Unreadable => None,
    }
}

/// Collects Daily Audit status for the active repository on `target` (local filesystem or warm SSH)
/// on Apple Silicon E-cores (`ThreadQosClass::Utility`).
///
/// Returns `Ok(None)` when no git repository is linked to the active Session.
pub fn collect_daily_audit_status_for_host(
    target: &MetricsHostTarget,
    repo: Option<&RepoSlug>,
    active_cwd: Option<&str>,
) -> Result<Option<DailyAuditProbeResult>, CoreError> {
    let _qos = ScopedThreadQos::new(ThreadQosClass::Utility);
    let local_today = local_today_ymd();
    match target {
        MetricsHostTarget::Local { .. } => {
            let (repo_label, folder_name) = match repo {
                Some(slug) => {
                    let folder = active_cwd.and_then(find_local_git_root_name).or_else(|| {
                        active_cwd.and_then(|dir| {
                            Path::new(dir)
                                .file_name()
                                .and_then(OsStr::to_str)
                                .map(ToString::to_string)
                        })
                    });
                    (slug.full_name(), folder)
                }
                None => {
                    let Some(folder) = active_cwd.and_then(find_local_git_root_name) else {
                        return Ok(None);
                    };
                    (folder.clone(), Some(folder))
                }
            };
            let Some(home_dir) = std::env::var_os("HOME").map(PathBuf::from) else {
                return Ok(None);
            };
            let owo_home_env = std::env::var("OWO_HOME").ok();
            let outcome = read_local_audit_log_from_env(
                owo_home_env.as_deref(),
                &home_dir,
                repo,
                folder_name.as_deref(),
            );
            let status = evaluate_audit_outcome(outcome, local_today);
            Ok(Some(DailyAuditProbeResult {
                repo_label,
                evaluated_today_ymd: local_today,
                status,
            }))
        }
        MetricsHostTarget::RemoteSsh {
            ssh_alias,
            remote_config,
            ..
        } => {
            if let Some(slug) = repo {
                let folder_name = active_cwd
                    .and_then(|dir| Path::new(dir.trim()).file_name().and_then(OsStr::to_str));
                let candidate_slugs = audit_log_candidate_slugs(Some(slug), folder_name);
                let Some(script) = build_remote_daily_audit_script(&candidate_slugs) else {
                    return Ok(None);
                };
                let stdout = run_remote_ssh_script(
                    "collect_daily_audit_status_for_host",
                    ssh_alias,
                    remote_config.as_deref(),
                    &script,
                )?;
                let probe = parse_remote_daily_audit_output(&stdout, local_today);
                let status = evaluate_audit_outcome(probe.outcome, probe.today_ymd);
                Ok(Some(DailyAuditProbeResult {
                    repo_label: slug.full_name(),
                    evaluated_today_ymd: probe.today_ymd,
                    status,
                }))
            } else {
                let Some(cwd) = active_cwd.map(str::trim).filter(|dir| !dir.is_empty()) else {
                    return Ok(None);
                };
                let Some(script) = build_remote_daily_audit_script_for_cwd(cwd) else {
                    return Ok(None);
                };
                let stdout = run_remote_ssh_script(
                    "collect_daily_audit_status_for_host",
                    ssh_alias,
                    remote_config.as_deref(),
                    &script,
                )?;
                let probe = parse_remote_daily_audit_output(&stdout, local_today);
                let Some(repo_label) = probe.repo_label else {
                    return Ok(None);
                };
                let status = evaluate_audit_outcome(probe.outcome, probe.today_ymd);
                Ok(Some(DailyAuditProbeResult {
                    repo_label,
                    evaluated_today_ymd: probe.today_ymd,
                    status,
                }))
            }
        }
    }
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

/// Collects strictly provider-isolated plan quota, Host wall-clock epoch, and optional direct `agy`
/// per-session transcript context for `active_cwd` on Apple Silicon E-cores (`ThreadQosClass::Utility`).
///
/// `QuotaProvider::Claude` reads only `usage.txt` and never falls back to `agy usage --json`;
/// `QuotaProvider::Antigravity` queries throttled `agy usage --json` and never reads `usage.txt`;
/// `QuotaProvider::Codex` and `QuotaProvider::None` perform zero quota probes.
pub fn collect_provider_usage_and_agy_context_for_host(
    target: &MetricsHostTarget,
    provider: QuotaProvider,
    collect_usage: bool,
    active_cwd: Option<&str>,
    explicit_override: Option<&str>,
) -> Result<(ProviderQuotaResult, i64, Option<AgySessionContext>), CoreError> {
    let _qos = ScopedThreadQos::new(ThreadQosClass::Utility);
    let now_epoch_secs = current_epoch_secs();
    match target {
        MetricsHostTarget::Local { host_id } => {
            let quota = if !collect_usage {
                ProviderQuotaResult::None
            } else {
                match provider {
                    QuotaProvider::Claude => {
                        ProviderQuotaResult::Claude(read_local_usage_cache(explicit_override))
                    }
                    QuotaProvider::Antigravity => ProviderQuotaResult::Antigravity(
                        collect_local_agy_quota(host_id, now_epoch_secs),
                    ),
                    QuotaProvider::Codex | QuotaProvider::None => ProviderQuotaResult::None,
                }
            };
            let agy_context = read_local_agy_session_context(active_cwd);
            Ok((quota, now_epoch_secs, agy_context))
        }
        MetricsHostTarget::RemoteSsh {
            host_id,
            ssh_alias,
            remote_config,
        } => {
            let want_agy_usage = collect_usage && provider == QuotaProvider::Antigravity;
            let want_claude_usage = collect_usage && provider == QuotaProvider::Claude;
            let want_context = active_cwd.map(str::trim).is_some_and(|dir| !dir.is_empty());
            if !want_agy_usage && !want_claude_usage && !want_context {
                return Ok((ProviderQuotaResult::None, now_epoch_secs, None));
            }
            let probe_guard = if want_agy_usage {
                AgyUsageProbeGuard::begin(host_id.clone(), now_epoch_secs)
            } else {
                None
            };
            let effective_provider = if want_claude_usage {
                QuotaProvider::Claude
            } else if want_agy_usage || want_context {
                QuotaProvider::Antigravity
            } else {
                QuotaProvider::None
            };
            let script = build_remote_usage_cache_script_for_provider(
                active_cwd,
                effective_provider,
                probe_guard.is_some(),
            );
            let stdout = run_remote_ssh_script(
                "collect_provider_usage_and_agy_context_for_host",
                ssh_alias,
                remote_config.as_deref(),
                &script,
            )?;
            let probe = parse_collected_usage_and_context_output(&stdout, now_epoch_secs);
            let quota = if !collect_usage {
                ProviderQuotaResult::None
            } else {
                match provider {
                    QuotaProvider::Claude => ProviderQuotaResult::Claude(probe.usage_cache),
                    QuotaProvider::Antigravity => {
                        let resolved = resolve_remote_agy_quota_with_cache(
                            host_id,
                            probe.agy_usage_attempted,
                            probe.agy_quota,
                            probe_guard,
                            current_epoch_secs(),
                        );
                        ProviderQuotaResult::Antigravity(resolved)
                    }
                    QuotaProvider::Codex | QuotaProvider::None => ProviderQuotaResult::None,
                }
            };
            Ok((quota, probe.epoch_secs, probe.agy_context))
        }
    }
}

/// Collects the Claude `usage.txt` cache state, Host wall-clock epoch, and optional direct `agy`
/// per-session transcript context for `active_cwd` on Apple Silicon E-cores (`ThreadQosClass::Utility`).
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
    let (quota, epoch_secs, agy_context) = collect_provider_usage_and_agy_context_for_host(
        target,
        QuotaProvider::Claude,
        true,
        active_cwd,
        explicit_override,
    )?;
    let usage = match quota {
        ProviderQuotaResult::Claude(state) => state,
        ProviderQuotaResult::Antigravity(_)
        | ProviderQuotaResult::Codex(_)
        | ProviderQuotaResult::None => UsageCacheState::Missing,
    };
    Ok((usage, epoch_secs, agy_context))
}

/// Collects only the Claude `usage.txt` cache TSV and Host wall-clock epoch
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
        read_local_usage_cache(explicit_usage_override)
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
///
/// Strictly isolates Claude `usage.txt` (`snapshot.agent_usage`) from Antigravity multi-pool quota.
fn collect_remote_metrics_with_options(
    host_id: HostId,
    ssh_alias: &str,
    remote_config: Option<&RemoteHostConfig>,
    previous_cpu_ticks: Option<&CpuTicksSample>,
    collect_usage: bool,
) -> Result<SystemMetricsSnapshot, CoreError> {
    let (snapshot, _agy_quota) = collect_remote_metrics_and_agy_quota(
        host_id,
        ssh_alias,
        remote_config,
        previous_cpu_ticks,
        collect_usage,
        false,
    )?;
    Ok(snapshot)
}

/// Collects live remote CPU/RAM/Disk metrics along with independently isolated Claude `usage.txt`
/// (`snapshot.agent_usage`) and optional Antigravity multi-pool `AgyQuotaSnapshot` in one SSH round trip.
fn collect_remote_metrics_and_agy_quota(
    host_id: HostId,
    ssh_alias: &str,
    remote_config: Option<&RemoteHostConfig>,
    previous_cpu_ticks: Option<&CpuTicksSample>,
    collect_claude_usage: bool,
    collect_agy_quota: bool,
) -> Result<(SystemMetricsSnapshot, Option<AgyQuotaSnapshot>), CoreError> {
    let local_now = current_epoch_secs();
    let probe_guard = if collect_agy_quota {
        AgyUsageProbeGuard::begin(host_id.clone(), local_now)
    } else {
        None
    };
    let script = build_remote_metrics_collection_script_with_agy_mode(
        previous_cpu_ticks.is_none(),
        probe_guard.is_some(),
        true,
    );
    let stdout =
        run_remote_ssh_script("collect_remote_metrics", ssh_alias, remote_config, &script)?;
    let mut probe = parse_collected_metrics_output_with_agy(
        host_id.clone(),
        &stdout,
        previous_cpu_ticks,
        local_now,
    )?;
    if !collect_claude_usage {
        probe.snapshot.agent_usage = UsageCacheState::Missing;
    }
    let agy_quota = if collect_agy_quota {
        resolve_remote_agy_quota_with_cache(
            &host_id,
            probe.agy_usage_attempted,
            probe.agy_quota,
            probe_guard,
            current_epoch_secs(),
        )
    } else {
        None
    };
    Ok((probe.snapshot, agy_quota))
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

    use owo_mux_core::{
        AgentUsageMetrics, AgyQuotaPool, AgyQuotaPoolKind, AgyQuotaSnapshot, HostId, QuotaProvider,
        QuotaWindowState, UsageCacheState,
    };

    use super::{
        AgyUsageProbeGuard, MetricsHostTarget, ProviderQuotaResult, collect_metrics_for_host,
        collect_provider_usage_and_agy_context_for_host, collect_status_bar_metrics_for_host,
        collect_usage_and_agy_context_for_host, collect_usage_cache_for_host,
        invalidate_agy_usage_cache_for_host, invalidate_all_agy_usage_caches,
        resolve_agy_binary_from, resolve_provider_quota_isolated,
        resolve_remote_agy_quota_with_cache,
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
        let root =
            std::env::temp_dir().join(format!("owo-mux-agy-bin-test-{}", std::process::id()));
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
    fn isolates_claude_antigravity_codex_and_shell_quotas_without_cross_provider_bleed()
    -> Result<(), Box<dyn std::error::Error>> {
        let host = HostId::new("remote-provider-isolation-test-host");
        let agy_snapshot = AgyQuotaSnapshot {
            epoch_secs: 2_000,
            pools: vec![
                AgyQuotaPool {
                    kind: AgyQuotaPoolKind::Gemini,
                    name: "Gemini Models".into(),
                    five_hour_state: QuotaWindowState::Disabled,
                    seven_day_state: QuotaWindowState::Active(100),
                    usage: AgentUsageMetrics {
                        epoch_secs: 2_000,
                        five_hour_percent: 0.0,
                        five_hour_reset: String::new(),
                        seven_day_percent: 100.0,
                        seven_day_reset: "3d".into(),
                        pace_percent: -52,
                        five_hour_disabled: true,
                        five_hour_unavailable: false,
                    },
                    has_real_reset: true,
                },
                AgyQuotaPool {
                    kind: AgyQuotaPoolKind::ThirdParty,
                    name: "Claude and GPT models".into(),
                    five_hour_state: QuotaWindowState::Active(0),
                    seven_day_state: QuotaWindowState::Active(4),
                    usage: AgentUsageMetrics {
                        epoch_secs: 2_000,
                        five_hour_percent: 0.0,
                        five_hour_reset: String::new(),
                        seven_day_percent: 4.0,
                        seven_day_reset: "6d".into(),
                        pace_percent: 10,
                        five_hour_disabled: false,
                        five_hour_unavailable: false,
                    },
                    has_real_reset: true,
                },
            ],
        };
        let guard = AgyUsageProbeGuard::begin(host.clone(), 2_000);
        assert!(guard.is_some());
        let resolved_agy = resolve_remote_agy_quota_with_cache(
            &host,
            true,
            Some(agy_snapshot.clone()),
            guard,
            2_000,
        );
        assert_eq!(resolved_agy, Some(agy_snapshot.clone()));

        assert!(AgyUsageProbeGuard::begin(host.clone(), 2_030).is_none());
        let throttled_agy = resolve_remote_agy_quota_with_cache(&host, false, None, None, 2_030);
        assert_eq!(throttled_agy, Some(agy_snapshot.clone()));

        let claude_missing = resolve_provider_quota_isolated(
            QuotaProvider::Claude,
            UsageCacheState::Missing,
            Some(agy_snapshot.clone()),
        );
        assert_eq!(
            claude_missing,
            ProviderQuotaResult::Claude(UsageCacheState::Missing)
        );

        let claude_fresh = AgentUsageMetrics {
            epoch_secs: 2_025,
            five_hour_percent: 10.0,
            five_hour_reset: "4h".into(),
            seven_day_percent: 5.0,
            seven_day_reset: "6d".into(),
            pace_percent: 2,
            five_hour_disabled: false,
            five_hour_unavailable: false,
        };
        let agy_never_overridden = resolve_provider_quota_isolated(
            QuotaProvider::Antigravity,
            UsageCacheState::Available(claude_fresh.clone()),
            Some(agy_snapshot.clone()),
        );
        assert_eq!(
            agy_never_overridden,
            ProviderQuotaResult::Antigravity(Some(agy_snapshot.clone()))
        );

        assert_eq!(
            resolve_provider_quota_isolated(
                QuotaProvider::Codex,
                UsageCacheState::Available(claude_fresh.clone()),
                Some(agy_snapshot.clone()),
            ),
            ProviderQuotaResult::None
        );
        assert_eq!(
            resolve_provider_quota_isolated(
                QuotaProvider::None,
                UsageCacheState::Available(claude_fresh),
                Some(agy_snapshot),
            ),
            ProviderQuotaResult::None
        );

        let local_target = MetricsHostTarget::Local {
            host_id: HostId::new("local"),
        };
        let (shell_quota, _, shell_ctx) = collect_provider_usage_and_agy_context_for_host(
            &local_target,
            QuotaProvider::None,
            true,
            None,
            None,
        )?;
        assert_eq!(shell_quota, ProviderQuotaResult::None);
        assert!(shell_ctx.is_none());
        Ok(())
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
        guard_a.finish_snapshot(true, None, 10_000);
        let guard_b = AgyUsageProbeGuard::begin(host_b.clone(), 10_000)
            .ok_or("expected initial host_b guard")?;
        guard_b.finish_snapshot(true, None, 10_000);

        assert!(AgyUsageProbeGuard::begin(host_a.clone(), 10_010).is_none());
        assert!(AgyUsageProbeGuard::begin(host_b.clone(), 10_010).is_none());

        invalidate_agy_usage_cache_for_host(&host_a);
        let reprobe_a = AgyUsageProbeGuard::begin(host_a.clone(), 10_010)
            .ok_or("expected host_a reprobe after targeted invalidation")?;
        assert!(AgyUsageProbeGuard::begin(host_b.clone(), 10_010).is_none());
        reprobe_a.finish_snapshot(true, None, 10_010);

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

    #[test]
    fn local_today_ymd_and_local_git_root_detection_work_cleanly()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{find_local_git_root_name, local_today_ymd};
        let (year, month, day) = local_today_ymd();
        assert!(owo_mux_core::is_valid_civil_date(year, month, day));
        assert!(year >= 2020);

        let root =
            std::env::temp_dir().join(format!("owo-mux-git-root-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let plain_dir = root.join("plain");
        let repo_root = root.join("sample-repo");
        let nested_dir = repo_root.join("src/nested");
        std::fs::create_dir_all(&plain_dir)?;
        std::fs::create_dir_all(repo_root.join(".git"))?;
        std::fs::create_dir_all(&nested_dir)?;

        let plain_str = plain_dir.to_str().ok_or("non-utf8 plain dir")?;
        let nested_str = nested_dir.to_str().ok_or("non-utf8 nested dir")?;
        assert_eq!(find_local_git_root_name(plain_str), None);
        assert_eq!(
            find_local_git_root_name(nested_str).as_deref(),
            Some("sample-repo")
        );

        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn merge_claude_usage_with_hook_prefers_live_when_cache_missing_or_older() {
        use super::merge_claude_usage_with_hook;

        let make_metrics = |epoch_secs: i64, five_hour_percent: f32| AgentUsageMetrics {
            epoch_secs,
            five_hour_percent,
            five_hour_reset: "2h".into(),
            seven_day_percent: 15.0,
            seven_day_reset: "5d".into(),
            pace_percent: 4,
            five_hour_disabled: false,
            five_hour_unavailable: false,
        };

        let live = make_metrics(2_000, 33.0);
        assert_eq!(
            merge_claude_usage_with_hook(UsageCacheState::Missing, Some(live.clone())),
            UsageCacheState::Available(live.clone()),
            "missing cache must use live Claude hook rate_limits"
        );
        assert_eq!(
            merge_claude_usage_with_hook(UsageCacheState::Unreadable, Some(live.clone())),
            UsageCacheState::Available(live.clone()),
            "unreadable cache must use live Claude hook rate_limits"
        );

        let older_cache = make_metrics(1_500, 12.0);
        assert_eq!(
            merge_claude_usage_with_hook(
                UsageCacheState::Available(older_cache),
                Some(live.clone())
            ),
            UsageCacheState::Available(live.clone()),
            "strictly newer live hook must supersede older file cache"
        );

        let newer_cache = make_metrics(2_500, 44.0);
        assert_eq!(
            merge_claude_usage_with_hook(
                UsageCacheState::Available(newer_cache.clone()),
                Some(live)
            ),
            UsageCacheState::Available(newer_cache),
            "newer file cache must win over older hook snapshot"
        );

        assert_eq!(
            merge_claude_usage_with_hook(UsageCacheState::Missing, None),
            UsageCacheState::Missing
        );
    }
}
