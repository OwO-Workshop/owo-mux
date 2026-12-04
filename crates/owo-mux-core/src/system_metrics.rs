use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
#[cfg(target_os = "macos")]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use crate::agent_detect::DetectedAgentKind;
use crate::domain::{HostId, SessionTelemetry};
use crate::error::CoreError;
use crate::input::shell_single_quote;
use crate::json::{JsonValue, parse_json};
use crate::settings::StatusBarSettings;
use crate::terminal_bridge::{
    OWO_TOKEN_ALERT_HEX, OWO_TOKEN_HAPPY_HEX, OWO_TOKEN_IDLE_HEX, OWO_TOKEN_WORKING_HEX,
};

/// Load percentage below which CPU, memory, and storage bars render in green (`< 60%`).
const LOAD_WARN_THRESHOLD_PERCENT: f32 = 60.0;
/// Load percentage at or above which CPU, memory, and storage bars render in red (`>= 85%`).
const LOAD_HIGH_THRESHOLD_PERCENT: f32 = 85.0;
/// Maximum age in seconds before cached agent usage data is flagged as stale (`5 minutes`).
const USAGE_STALE_THRESHOLD_SECS: i64 = 300;
/// Minimum pace percentage classified as `PaceMood::Coasting` (`>= +5%`).
const PACE_COASTING_MIN: i32 = 5;
/// Minimum pace percentage classified as `PaceMood::OnPace` (`> -5%`, i.e., `-4..=4`).
const PACE_ON_PACE_MIN: i32 = -4;
/// Minimum pace percentage classified as `PaceMood::BurningFast` (`> -15%`, i.e., `-14..=-5`).
const PACE_BURNING_FAST_MIN: i32 = -14;
/// Default maximum number of top RSS process groups retained in a snapshot (matches the 10-row modal table).
pub const DEFAULT_TOP_MEMORY_PROCESS_LIMIT: usize = 10;
/// Maximum Unicode character length retained for a process display name (matching `system-tui`).
const MAX_PROCESS_NAME_DISPLAY_CHARS: usize = 24;
/// Background polling cadence in milliseconds while the System Monitor modal is open (`1 Hz`).
pub const SYSTEM_MONITOR_POLL_INTERVAL_MS: u64 = 1_000;
/// Background usage cache refresh cadence in milliseconds while the Bottom Status Bar is visible and window-active (`10 s`).
pub const STATUS_BAR_USAGE_REFRESH_INTERVAL_MS: u64 = 10_000;
/// Context window percentage threshold at or above which the Bottom Status Bar renders yellow (`60..=79%`, per `statusline/README.md`).
const STATUS_BAR_CONTEXT_YELLOW_MIN_PERCENT: u8 = 60;
/// Context window percentage threshold at or above which the Bottom Status Bar renders red (`>= 80%`, per `statusline/README.md`).
const STATUS_BAR_CONTEXT_RED_MIN_PERCENT: u8 = 80;
/// Plan quota percentage threshold at or above which the Bottom Status Bar renders yellow (`50..=79%`, per `statusline/README.md`).
const STATUS_BAR_PLAN_YELLOW_MIN_PERCENT: u8 = 50;
/// Plan quota percentage threshold at or above which the Bottom Status Bar renders red (`>= 80%`, per `statusline/README.md`).
const STATUS_BAR_PLAN_RED_MIN_PERCENT: u8 = 80;
/// Visual separator joining Bottom Status Bar segments in plain-text projection and UI chrome.
const STATUS_BAR_SEGMENT_SEPARATOR: &str = " \u{00b7} ";
/// Short initial CPU tick sampling window in milliseconds when no prior tick sample exists for a Host.
pub const SYSTEM_MONITOR_INITIAL_CPU_SAMPLE_MS: u64 = 120;
/// Maximum byte size accepted when reading `$OWO_HOME/cache/usage.txt` fail-closed (`4 KiB`).
pub const MAX_USAGE_CACHE_FILE_BYTES: usize = 4_096;
/// Maximum Unicode scalar count retained for a reset countdown string (`3h36m`, `6d8h`).
const MAX_USAGE_RESET_CHARS: usize = 32;
/// macOS `<sys/fcntl.h>` `O_NOFOLLOW` refusing to follow symlinks atomically on `open(2)`.
#[cfg(target_os = "macos")]
const MACOS_O_NOFOLLOW: i32 = 0x0000_0100;
/// macOS `<sys/fcntl.h>` `O_NONBLOCK` preventing blocking on unexpected FIFOs during `open(2)`.
#[cfg(target_os = "macos")]
const MACOS_O_NONBLOCK: i32 = 0x0000_0004;
/// Canonical relative directory name for `$OWO_HOME` under `$HOME` (`~/.owo`).
const CANONICAL_OWO_HOME_DIR_NAME: &str = ".owo";
/// Legacy relative directory name for `$OWO_HOME` fallback under `$HOME` (`~/context`).
const LEGACY_OWO_HOME_DIR_NAME: &str = "context";
/// Relative path under `$OWO_HOME` holding the passive `OwO Monitor` / statusline usage TSV row.
const OWO_HOME_USAGE_RELATIVE_PATH: &str = "cache/usage.txt";
/// Primary relative path under `$HOME` checked for cached agent usage TSV data.
const PRIMARY_USAGE_CACHE_RELATIVE_PATH: &str = "context/cache/usage.txt";
/// Fallback relative path under `$HOME` checked when the primary usage cache is absent.
const FALLBACK_USAGE_CACHE_RELATIVE_PATH: &str = ".claude/statusline/usage.txt";
/// Delimiter marking the remote wall-clock Unix epoch section.
const REMOTE_METRICS_SECTION_EPOCH: &str = "===EPOCH===";
/// Delimiter marking the remote `uname -s` OS section.
const REMOTE_METRICS_SECTION_OS: &str = "===OS===";
/// Delimiter marking the first per-core CPU tick sample section.
const REMOTE_METRICS_SECTION_CPU_TICKS_1: &str = "===CPU_TICKS_1===";
/// Delimiter marking the optional second per-core CPU tick sample section.
const REMOTE_METRICS_SECTION_CPU_TICKS_2: &str = "===CPU_TICKS_2===";
/// Delimiter marking the fallback `top` CPU summary section on macOS.
const REMOTE_METRICS_SECTION_TOP_CPU: &str = "===TOP_CPU===";
/// Delimiter marking the `sysctl -n hw.memsize` section on macOS.
const REMOTE_METRICS_SECTION_MEMSIZE: &str = "===MEMSIZE===";
/// Delimiter marking the `sysctl -n vm.swapusage` section on macOS.
const REMOTE_METRICS_SECTION_SWAPUSAGE: &str = "===SWAPUSAGE===";
/// Delimiter marking the `vm_stat` output section on macOS.
const REMOTE_METRICS_SECTION_VM_STAT: &str = "===VM_STAT===";
/// Delimiter marking the `/proc/meminfo` output section on Linux.
const REMOTE_METRICS_SECTION_MEMINFO: &str = "===MEMINFO===";
/// Delimiter marking the `ps -axo rss=,comm=` output section.
const REMOTE_METRICS_SECTION_PS: &str = "===PS===";
/// Delimiter marking the `df -Pk` output section.
const REMOTE_METRICS_SECTION_DF: &str = "===DF===";
/// Delimiter marking the agent usage cache file section.
const REMOTE_METRICS_SECTION_USAGE: &str = "===USAGE===";
/// Delimiter marking the fallback `agy usage --json` payload section.
const REMOTE_METRICS_SECTION_AGY_USAGE: &str = "===AGY_USAGE===";
/// Delimiter marking the direct `agy` per-session transcript context section.
const REMOTE_METRICS_SECTION_AGY_CONTEXT: &str = "===AGY_CONTEXT===";
/// Sentinel emitted in the remote `===USAGE===` section when neither cache path exists.
const REMOTE_USAGE_MISSING_SENTINEL: &str = "__OWO_MUX_USAGE_MISSING__";
/// Minimum cooldown in seconds between `agy usage --json` fallback polls per Host so 10 s / 1 s UI timers never spam quota RPCs (`PROG-051`).
pub const AGY_USAGE_POLL_COOLDOWN_SECS: i64 = 60;
/// Maximum number of trailing bytes read from an `agy` session `transcript.jsonl` log (`64 KiB`, enough for recent model turns without loading full transcripts) (`PROG-051`).
pub const AGY_TRANSCRIPT_TAIL_BYTES: usize = 65_536;
/// Seconds per 7-day plan window (`7 * 86_400`) used for burn-rate pace calculation (`PROG-051`).
const SECS_PER_WEEK: i64 = 604_800;
/// Minimum Unix epoch timestamp treated as a real `agy` quota reset time (`1970-01-02T00:00:00Z`, excluding unused `1970-01-01T00:00:00Z` buckets) (`PROG-051`).
const AGY_USAGE_EPOCH_MIN_VALID_SECS: i64 = 86_400;
/// Default context window size in tokens for Gemini 2.5/3/4/Pro and unknown `agy` models (`1M` tokens) (`PROG-051`).
const AGY_CONTEXT_WINDOW_DEFAULT: u64 = 1_000_000;
/// Context window size in tokens for 1M-context Claude 4.6+ / 5.x models (`PROG-051`).
const AGY_CONTEXT_WINDOW_CLAUDE_1M: u64 = 1_000_000;
/// Context window size in tokens for legacy 200k-context Claude models (`PROG-051`).
const AGY_CONTEXT_WINDOW_CLAUDE_200K: u64 = 200_000;
/// Relative path under `$HOME` holding the `agy` workspace-cwd to conversation-UUID index (`PROG-051`).
const AGY_LAST_CONVERSATIONS_RELATIVE_PATH: &str =
    ".gemini/antigravity-cli/cache/last_conversations.json";
/// Relative directory under `$HOME` holding per-conversation `agy` artifacts and transcript logs (`PROG-051`).
const AGY_BRAIN_RELATIVE_PATH: &str = ".gemini/antigravity-cli/brain";
/// Relative path inside an `agy` conversation directory holding its JSONL transcript log (`PROG-051`).
const AGY_TRANSCRIPT_LOG_RELATIVE_PATH: &str = ".system_generated/logs/transcript.jsonl";
/// Recognized trailing reasoning-effort suffixes formatted as `<Model>·<effort>` (`PROG-051`).
const AGY_MODEL_EFFORT_SUFFIXES: [&str; 6] = ["low", "medium", "high", "max", "minimal", "xhigh"];
/// Compact token threshold at which raw counts switch to rounded `k` suffixes (`PROG-051`).
const TOKENS_PER_THOUSAND: u64 = 1_000;
/// Compact token threshold at which `k` suffixes switch to 1-decimal `M` suffixes (`PROG-051`).
const TOKENS_PER_MILLION: u64 = 1_000_000;
/// Token value whose rounded-thousands display reaches `1000k` and therefore promotes to `1.0M` (`PROG-051`).
const TOKENS_PROMOTE_TO_MILLION_THRESHOLD: u64 = 999_500;

/// Default macOS virtual memory page size in bytes when the `vm_stat` header omits it.
const DEFAULT_MACOS_PAGE_SIZE_BYTES: u64 = 4_096;
/// Bytes per kibibyte used by `ps`/`df`/`/proc/meminfo` and byte formatting.
const KIBIBYTE: u64 = 1_024;
/// Seconds per minute used for compact duration formatting.
const SECS_PER_MINUTE: u64 = 60;
/// Seconds per hour used for compact duration formatting.
const SECS_PER_HOUR: u64 = 3_600;
/// Seconds per day used for compact duration formatting.
const SECS_PER_DAY: u64 = 86_400;
/// Ordered binary unit suffixes used by `format_bytes`.
const BYTE_UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
/// macOS system mount points excluded from Storage gauges as non-user virtual volumes.
const IGNORED_STORAGE_MOUNT_EXACT: [&str; 8] = [
    "/dev",
    "/System/Volumes/VM",
    "/System/Volumes/Preboot",
    "/System/Volumes/Update",
    "/System/Volumes/xarts",
    "/System/Volumes/iSCPreboot",
    "/System/Volumes/Hardware",
    "/home/auto",
];
/// Mount point prefixes excluded from Storage gauges (ephemeral runtime mounts and cryptexes).
const IGNORED_STORAGE_MOUNT_PREFIXES: [&str; 4] = [
    "/System/Volumes/Update/",
    "/private/var/run/com.apple.security.cryptexd/",
    "/dev/",
    "/proc",
];
/// Filesystem device names excluded from Storage gauges as virtual/pseudo filesystems.
const IGNORED_STORAGE_FILESYSTEMS: [&str; 6] =
    ["devfs", "tmpfs", "devtmpfs", "proc", "sysfs", "overlay"];

/// Semantic load severity threshold mapping percentage utilization to green/yellow/red indicators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LoadLevel {
    /// Utilization strictly below `60%` (green).
    Normal,
    /// Utilization in `60%..85%` (yellow).
    Elevated,
    /// Utilization at or above `85%` (red).
    Critical,
}

/// Classifies percentage utilization into green (`<60%`), yellow (`<85%`), or red (`>=85%`).
///
/// Non-finite or negative inputs map safely to `LoadLevel::Normal`.
pub fn classify_load_level(percent: f32) -> LoadLevel {
    if !percent.is_finite() || percent < LOAD_WARN_THRESHOLD_PERCENT {
        LoadLevel::Normal
    } else if percent < LOAD_HIGH_THRESHOLD_PERCENT {
        LoadLevel::Elevated
    } else {
        LoadLevel::Critical
    }
}

/// Qualitative agent plan burn-rate mood derived from the cached pace percentage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaceMood {
    /// Comfortably ahead of the even-burn curve (`pace >= +5%`).
    Coasting,
    /// Tracking close to the even-burn curve (`-4%..=+4%`).
    OnPace,
    /// Burning meaningfully faster than the even-burn curve (`-14%..=-5%`).
    BurningFast,
    /// Far behind the even-burn curve (`pace <= -15%`).
    TorchingIt,
}

impl PaceMood {
    /// Returns the emoji and plain-English mood label matching `system-tui`.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Coasting => "\u{1f634} coasting",
            Self::OnPace => "\u{1f44c} on pace",
            Self::BurningFast => "\u{1f525} burning fast",
            Self::TorchingIt => "\u{1f525}\u{1f525} torching it",
        }
    }

    /// Maps this burn-rate mood to its semantic green/yellow/red `LoadLevel`.
    pub const fn load_level(self) -> LoadLevel {
        match self {
            Self::Coasting | Self::OnPace => LoadLevel::Normal,
            Self::BurningFast => LoadLevel::Elevated,
            Self::TorchingIt => LoadLevel::Critical,
        }
    }
}

/// Classifies signed `pace_percent` into `PaceMood` using `system-tui`'s exact thresholds.
pub const fn classify_pace_mood(pace_percent: i32) -> PaceMood {
    if pace_percent >= PACE_COASTING_MIN {
        PaceMood::Coasting
    } else if pace_percent >= PACE_ON_PACE_MIN {
        PaceMood::OnPace
    } else if pace_percent >= PACE_BURNING_FAST_MIN {
        PaceMood::BurningFast
    } else {
        PaceMood::TorchingIt
    }
}

/// Cumulative CPU tick counters for a single logical core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CpuCoreTicks {
    /// User-space execution ticks.
    pub user: u64,
    /// Kernel/system execution ticks (including Linux IRQ/softirq/steal when present).
    pub system: u64,
    /// Idle ticks (including Linux iowait when present).
    pub idle: u64,
    /// Low-priority (nice) user-space ticks.
    pub nice: u64,
}

impl CpuCoreTicks {
    /// Returns total non-idle ticks for this core, clamping on `u64` saturation.
    pub const fn busy_ticks(self) -> u64 {
        self.user
            .saturating_add(self.system)
            .saturating_add(self.nice)
    }

    /// Returns total ticks across all execution states for this core, clamping on `u64` saturation.
    pub const fn total_ticks(self) -> u64 {
        self.busy_ticks().saturating_add(self.idle)
    }
}

/// Ordered per-core cumulative CPU tick snapshot used to compute utilization deltas across polls.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CpuTicksSample {
    /// Per-core tick counters indexed by logical CPU ordinal (`0..N`).
    pub per_core: Vec<CpuCoreTicks>,
}

/// Computed global and per-core CPU utilization percentages in `0.0..=100.0`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CpuMetrics {
    /// Aggregate CPU utilization percentage across all logical cores.
    pub global_percent: f32,
    /// Individual CPU utilization percentage for each logical core.
    pub per_core_percent: Vec<f32>,
}

/// RAM and Swap usage counters in bytes for one Host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryMetrics {
    /// Resident active/wired/compressed RAM currently in use, in bytes.
    pub ram_used_bytes: u64,
    /// Total physical RAM installed on the Host, in bytes.
    pub ram_total_bytes: u64,
    /// Swap space currently occupied, in bytes.
    pub swap_used_bytes: u64,
    /// Total configured swap capacity, in bytes.
    pub swap_total_bytes: u64,
}

impl MemoryMetrics {
    /// Returns RAM utilization as a clamped percentage in `0.0..=100.0`.
    pub fn ram_percent(&self) -> f32 {
        usage_percent(self.ram_used_bytes, self.ram_total_bytes)
    }

    /// Returns Swap utilization as a clamped percentage in `0.0..=100.0`.
    pub fn swap_percent(&self) -> f32 {
        usage_percent(self.swap_used_bytes, self.swap_total_bytes)
    }
}

/// Aggregated RSS memory usage for a single process name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessMemoryEntry {
    /// Display process basename truncated to `MAX_PROCESS_NAME_DISPLAY_CHARS`.
    pub name: String,
    /// Summed resident set size (RSS) across processes sharing `name`, in bytes.
    pub rss_bytes: u64,
}

/// Capacity and utilization counters for one mounted storage volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageVolume {
    /// POSIX mount point path (for example `"/"` or `"/Volumes/DataDisk"`).
    pub mount_point: String,
    /// Occupied bytes computed as `total_bytes.saturating_sub(available_bytes)` to reflect APFS container availability.
    pub used_bytes: u64,
    /// Total filesystem capacity in bytes.
    pub total_bytes: u64,
}

impl StorageVolume {
    /// Returns volume utilization as a clamped percentage in `0.0..=100.0`.
    pub fn used_percent(&self) -> f32 {
        usage_percent(self.used_bytes, self.total_bytes)
    }
}

/// Plan-quota provider namespace isolating per-Host usage caches across distinct coding agents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QuotaProvider {
    /// Anthropic Claude Code subscription quota (`usage.txt` cache).
    Claude,
    /// Google Antigravity (`agy`) multi-pool subscription quota (`agy usage --json`).
    Antigravity,
    /// OpenAI Codex subscription quota.
    Codex,
    /// No subscription plan quota (interactive shells and API-billed agents).
    None,
}

/// Maps a detected Session agent to its isolated `QuotaProvider` namespace (`RULE-027`).
pub const fn quota_provider_for_agent(agent: DetectedAgentKind) -> QuotaProvider {
    match agent {
        DetectedAgentKind::ClaudeCode => QuotaProvider::Claude,
        DetectedAgentKind::GeminiAntigravity => QuotaProvider::Antigravity,
        DetectedAgentKind::Codex => QuotaProvider::Codex,
        DetectedAgentKind::GeminiCli | DetectedAgentKind::OpenCli | DetectedAgentKind::Shell => {
            QuotaProvider::None
        }
    }
}

/// Explicit availability state for a rolling plan quota window (`5h` or `7d`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuotaWindowState {
    /// Active quota window with normalized whole-percent utilization (`0..=100`).
    Active(u8),
    /// Provider explicitly marked this window disabled (`"disabled": true`); renders dim `off`.
    Disabled,
    /// Window omitted or unavailable in the provider payload.
    Unavailable,
}

/// Parsed 6-field agent plan usage cache entry written by the statusline hook or `agy usage --json`.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentUsageMetrics {
    /// Unix timestamp in seconds when the cache row was written.
    pub epoch_secs: i64,
    /// Five-hour rolling quota utilization percentage.
    pub five_hour_percent: f32,
    /// Human-readable time until the 5-hour window resets (for example `"1h31m"`).
    pub five_hour_reset: String,
    /// Seven-day rolling quota utilization percentage.
    pub seven_day_percent: f32,
    /// Human-readable time until the 7-day window resets (for example `"6d5h"`).
    pub seven_day_reset: String,
    /// Signed pace delta percentage relative to even burn across the 7-day window.
    pub pace_percent: i32,
    /// `true` when the provider explicitly marked the 5-hour rolling window disabled (`"disabled": true`).
    pub five_hour_disabled: bool,
}

impl AgentUsageMetrics {
    /// Returns elapsed seconds since `epoch_secs` relative to `now_epoch_secs`, saturating at `0`.
    pub const fn age_secs(&self, now_epoch_secs: i64) -> i64 {
        let delta = now_epoch_secs.saturating_sub(self.epoch_secs);
        if delta < 0 { 0 } else { delta }
    }

    /// Returns `true` when the cached usage row is older than `USAGE_STALE_THRESHOLD_SECS` (`> 5m`).
    pub const fn is_stale(&self, now_epoch_secs: i64) -> bool {
        self.age_secs(now_epoch_secs) > USAGE_STALE_THRESHOLD_SECS
    }

    /// Returns the qualitative `PaceMood` for `self.pace_percent`.
    pub const fn pace_mood(&self) -> PaceMood {
        classify_pace_mood(self.pace_percent)
    }

    /// Returns the explicit `QuotaWindowState` for the 5-hour rolling window.
    pub fn five_hour_window_state(&self) -> QuotaWindowState {
        if self.five_hour_disabled {
            QuotaWindowState::Disabled
        } else {
            QuotaWindowState::Active(normalize_plan_percent(self.five_hour_percent))
        }
    }
}

/// Classified quota pool family returned by `agy usage --json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgyQuotaPoolKind {
    /// First-party Gemini models quota pool (`"Gem"`).
    Gemini,
    /// Third-party Claude / GPT / OpenAI models quota pool (`"3P"`).
    ThirdParty,
    /// Future or unrecognized quota pool family.
    Other,
}

impl AgyQuotaPoolKind {
    /// Returns the crisp inline Status Bar pool badge (`"Gem"`, `"3P"`, or `""`).
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Gemini => "Gem",
            Self::ThirdParty => "3P",
            Self::Other => "",
        }
    }
}

/// One parsed quota pool from `agy usage --json` (for example `"Gemini Models"` or `"Claude and GPT models"`).
#[derive(Debug, Clone, PartialEq)]
pub struct AgyQuotaPool {
    /// Classified pool family (`Gemini`, `ThirdParty`, or `Other`).
    pub kind: AgyQuotaPoolKind,
    /// Raw group display name from `agy usage --json`.
    pub name: String,
    /// Explicit 5-hour rolling window state (`Active(pct)`, `Disabled`, or `Unavailable`).
    pub five_hour_state: QuotaWindowState,
    /// Explicit 7-day rolling window state (`Active(pct)`, `Disabled`, or `Unavailable`).
    pub seven_day_state: QuotaWindowState,
    /// Normalized plan usage metrics for this pool (`five_hour_disabled` mirrors `five_hour_state == Disabled`).
    pub usage: AgentUsageMetrics,
    /// `true` when at least one active bucket carries a real non-epoch reset timestamp (`> 1970-01-02`).
    pub has_real_reset: bool,
}

impl AgyQuotaPool {
    /// Returns the short inline Status Bar badge (`"Gem"`, `"3P"`, or `""`).
    pub const fn badge(&self) -> &'static str {
        self.kind.badge()
    }
}

/// Complete multi-pool quota snapshot parsed from one `agy usage --json` invocation.
#[derive(Debug, Clone, PartialEq)]
pub struct AgyQuotaSnapshot {
    /// Wall-clock Unix epoch seconds when this snapshot was parsed.
    pub epoch_secs: i64,
    /// All parsed quota pools in payload order.
    pub pools: Vec<AgyQuotaPool>,
}

impl AgyQuotaSnapshot {
    /// Returns `true` when this snapshot is older than `USAGE_STALE_THRESHOLD_SECS` (`> 5m`).
    pub const fn is_stale(&self, now_epoch_secs: i64) -> bool {
        let delta = now_epoch_secs.saturating_sub(self.epoch_secs);
        let age = if delta < 0 { 0 } else { delta };
        age > USAGE_STALE_THRESHOLD_SECS
    }
}

/// Availability state of the agent usage cache file on a target Host.
#[derive(Debug, Clone, PartialEq)]
pub enum UsageCacheState {
    /// A valid 6-field TSV row was parsed from primary or fallback cache storage.
    Available(AgentUsageMetrics),
    /// A cache file existed on disk but could not be parsed as a 6-field usage TSV row.
    Unreadable,
    /// Neither primary (`~/context/cache/usage.txt`) nor fallback (`~/.claude/statusline/usage.txt`) existed.
    Missing,
}

/// Complete point-in-time system telemetry snapshot collected for one OwO Mux Host.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemMetricsSnapshot {
    /// Registered Host identifier this snapshot was collected from.
    pub host_id: HostId,
    /// Host wall-clock Unix epoch timestamp in seconds when collection ran.
    pub collected_at_epoch_secs: i64,
    /// Global and per-core CPU utilization metrics.
    pub cpu: CpuMetrics,
    /// Physical RAM and Swap utilization metrics.
    pub memory: MemoryMetrics,
    /// Top memory consumers grouped by process name, sorted descending by RSS bytes.
    pub top_processes: Vec<ProcessMemoryEntry>,
    /// Filtered list of meaningful mounted storage volumes.
    pub storage: Vec<StorageVolume>,
    /// Agent plan usage cache state from the target Host.
    pub agent_usage: UsageCacheState,
    /// Raw per-core CPU ticks captured during this poll to compute delta on the next tick.
    pub raw_cpu_ticks: Option<CpuTicksSample>,
}

/// Formats `bytes` into `system-tui`'s compact binary units (`B`, `K`, `M`, `G`, `T`).
pub fn format_bytes(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut unit_idx = 0usize;
    while value >= KIBIBYTE as f64 && unit_idx < BYTE_UNITS.len() - 1 {
        value /= KIBIBYTE as f64;
        unit_idx += 1;
    }
    if unit_idx == 0 {
        format!("{bytes}B")
    } else {
        format!("{value:.1}{}", BYTE_UNITS[unit_idx])
    }
}

/// Formats `secs` into `system-tui`'s compact elapsed duration (`9s`, `10m`, `1h23m`, `2d2h`).
pub fn format_duration_compact(secs: u64) -> String {
    let days = secs / SECS_PER_DAY;
    let hours = (secs / SECS_PER_HOUR) % 24;
    let minutes = (secs / SECS_PER_MINUTE) % 60;
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{secs}s"),
        (0, 0, mins) => format!("{mins}m"),
        (0, hrs, mins) => format!("{hrs}h{mins:02}m"),
        (d, hrs, _) => format!("{d}d{hrs}h"),
    }
}

/// Computes `used / total * 100.0`, returning `0.0` when `total == 0` and clamping to `0.0..=100.0`.
pub fn usage_percent(used: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.0;
    }
    ((used as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
}

/// Maps signed `pace_percent` and staleness to its canonical `owo-spec/tokens/tokens.json` hex color.
pub const fn pace_state_token_hex(pace_percent: i32, stale: bool) -> &'static str {
    if stale {
        return OWO_TOKEN_IDLE_HEX;
    }
    match classify_pace_mood(pace_percent) {
        PaceMood::Coasting | PaceMood::OnPace => OWO_TOKEN_HAPPY_HEX,
        PaceMood::BurningFast => OWO_TOKEN_WORKING_HEX,
        PaceMood::TorchingIt => OWO_TOKEN_ALERT_HEX,
    }
}

/// Validates an absolute, control-char-free, traversal-free directory path supplied via `$OWO_HOME`.
fn sanitize_owo_home_env(raw: Option<&str>) -> Option<PathBuf> {
    let trimmed = raw?.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    let path = Path::new(trimmed);
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return None;
    }
    Some(path.to_path_buf())
}

/// Resolves `$OWO_HOME` using the canonical 4-step precedence from `HARN-02`:
/// 1. Explicit valid `$OWO_HOME` env override (trailing slash stripped),
/// 2. `<home>/.owo` if it exists,
/// 3. `<home>/context` if it exists (legacy fallback),
/// 4. `<home>/.owo` default.
pub fn resolve_owo_home_from_env(owo_home_env: Option<&str>, home_dir: &Path) -> PathBuf {
    if let Some(explicit) = sanitize_owo_home_env(owo_home_env) {
        return explicit;
    }
    let canonical = home_dir.join(CANONICAL_OWO_HOME_DIR_NAME);
    if canonical.exists() {
        return canonical;
    }
    let legacy = home_dir.join(LEGACY_OWO_HOME_DIR_NAME);
    if legacy.exists() {
        return legacy;
    }
    canonical
}

/// Returns the ordered `[primary, fallback]` usage cache paths under `home_dir`.
pub fn usage_cache_candidate_paths(home_dir: &Path) -> [PathBuf; 2] {
    [
        home_dir.join(PRIMARY_USAGE_CACHE_RELATIVE_PATH),
        home_dir.join(FALLBACK_USAGE_CACHE_RELATIVE_PATH),
    ]
}

/// Resolves ordered passive usage TSV candidate paths honoring optional explicit override, `$OWO_HOME`,
/// `~/.owo`, `~/context`, and legacy `~/.claude/statusline`.
///
/// When `explicit_override` is `Some`, returns only that configured path so a misconfigured or unsafe
/// override fails closed rather than silently falling back to default paths.
pub fn usage_cache_candidate_paths_with_env(
    owo_home_env: Option<&str>,
    home_dir: &Path,
    explicit_override: Option<&Path>,
) -> Vec<PathBuf> {
    if let Some(explicit) = explicit_override {
        return vec![explicit.to_path_buf()];
    }
    let mut candidates = Vec::with_capacity(4);
    let mut push_unique = |candidate: PathBuf| {
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    };
    if let Some(owo_home) = sanitize_owo_home_env(owo_home_env) {
        push_unique(owo_home.join(OWO_HOME_USAGE_RELATIVE_PATH));
    }
    push_unique(
        home_dir
            .join(CANONICAL_OWO_HOME_DIR_NAME)
            .join(OWO_HOME_USAGE_RELATIVE_PATH),
    );
    push_unique(home_dir.join(PRIMARY_USAGE_CACHE_RELATIVE_PATH));
    push_unique(home_dir.join(FALLBACK_USAGE_CACHE_RELATIVE_PATH));
    candidates
}

/// Strips control characters and caps length for untrusted usage TSV reset countdown labels.
fn sanitize_usage_reset_field(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_USAGE_RESET_CHARS)
        .collect()
}

/// Opens `path` with `O_NOFOLLOW | O_NONBLOCK`, verifies `fstat` regular file, and performs a bounded `<= MAX_USAGE_CACHE_FILE_BYTES` read.
///
/// Returns `Ok(None)` when `path` does not exist, `Ok(Some(text))` on valid bounded UTF-8 read,
/// or `Err(())` when `path` is a symlink, non-regular file, oversized, or unreadable.
fn read_usage_cache_file_hardened(path: &Path) -> Result<Option<String>, ()> {
    if path
        .to_str()
        .is_some_and(|raw| raw.bytes().any(|b| b.is_ascii_control()))
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "macos")]
    options.custom_flags(MACOS_O_NOFOLLOW | MACOS_O_NONBLOCK);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let metadata = file.metadata().map_err(|_| ())?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_USAGE_CACHE_FILE_BYTES as u64 {
        return Err(());
    }
    let mut bytes = Vec::with_capacity(
        usize::try_from(metadata.len())
            .unwrap_or(MAX_USAGE_CACHE_FILE_BYTES)
            .min(MAX_USAGE_CACHE_FILE_BYTES),
    );
    let mut limited = file.take((MAX_USAGE_CACHE_FILE_BYTES as u64).saturating_add(1));
    limited.read_to_end(&mut bytes).map_err(|_| ())?;
    if bytes.len() > MAX_USAGE_CACHE_FILE_BYTES {
        return Err(());
    }
    String::from_utf8(bytes).map(Some).map_err(|_| ())
}

/// Parses a 6-field tab-separated agent usage cache row (`epoch\t5h%\t5h_reset\t7d%\t7d_reset\tpace`).
///
/// Returns `None` when fewer than 6 tab-separated fields exist, numeric fields fail to parse,
/// or percentage values are non-finite. Strips control characters from reset strings.
pub fn parse_usage_tsv(raw: &str) -> Option<AgentUsageMetrics> {
    let line = raw
        .lines()
        .map(|candidate| candidate.trim_end_matches(['\r', '\n']))
        .find(|candidate| !candidate.trim().is_empty())?;
    let fields: Vec<&str> = line.split('\t').collect();
    if fields.len() < 6 {
        return None;
    }
    let epoch_secs: i64 = fields[0].trim().parse().ok()?;
    let five_hour_percent: f32 = fields[1].trim().parse().ok()?;
    let seven_day_percent: f32 = fields[3].trim().parse().ok()?;
    let pace_percent: i32 = fields[5].trim().parse().ok()?;
    if !five_hour_percent.is_finite() || !seven_day_percent.is_finite() {
        return None;
    }
    Some(AgentUsageMetrics {
        epoch_secs,
        five_hour_percent: five_hour_percent.clamp(0.0, 100.0),
        five_hour_reset: sanitize_usage_reset_field(fields[2]),
        seven_day_percent: seven_day_percent.clamp(0.0, 100.0),
        seven_day_reset: sanitize_usage_reset_field(fields[4]),
        pace_percent,
        five_hour_disabled: false,
    })
}

/// Reads and parses the first readable usage cache from `candidates` using `O_NOFOLLOW`, regular-file `fstat`, and bounded reads (`RULE-027`).
fn load_usage_cache_from_candidates(candidates: &[PathBuf]) -> UsageCacheState {
    let mut saw_existing_file = false;
    for path in candidates {
        match read_usage_cache_file_hardened(path) {
            Ok(Some(contents)) => {
                saw_existing_file = true;
                if let Some(parsed) = parse_usage_tsv(&contents) {
                    return UsageCacheState::Available(parsed);
                }
            }
            Ok(None) => {}
            Err(()) => {
                saw_existing_file = true;
            }
        }
    }
    if saw_existing_file {
        UsageCacheState::Unreadable
    } else {
        UsageCacheState::Missing
    }
}

/// Reads and parses the agent usage cache under `home_dir`, checking primary before fallback (`PROG-074`).
pub fn load_usage_cache_from_home(home_dir: &Path) -> UsageCacheState {
    let candidates = usage_cache_candidate_paths(home_dir);
    load_usage_cache_from_candidates(&candidates)
}

/// Reads and parses the passive `$OWO_HOME/cache/usage.txt` cache across the 4-step resolver (`$OWO_HOME` -> `~/.owo` -> `~/context` -> legacy).
pub fn load_usage_cache_from_env(
    owo_home_env: Option<&str>,
    home_dir: &Path,
    explicit_override: Option<&Path>,
) -> UsageCacheState {
    let candidates =
        usage_cache_candidate_paths_with_env(owo_home_env, home_dir, explicit_override);
    load_usage_cache_from_candidates(&candidates)
}

/// Parses per-core CPU tick lines emitted by either macOS Mach probes (`cpuN user sys idle nice`)
/// or Linux `/proc/stat` (`cpuN user nice sys idle iowait [irq softirq steal ...]`).
pub fn parse_cpu_ticks(raw: &str) -> CpuTicksSample {
    let mut per_core = Vec::new();
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let Some(label) = parts.next() else {
            continue;
        };
        let Some(suffix) = label.strip_prefix("cpu") else {
            continue;
        };
        if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(values) = parts
            .map(|token| token.parse::<u64>())
            .collect::<Result<Vec<u64>, _>>()
        else {
            continue;
        };
        if values.len() == 4 {
            per_core.push(CpuCoreTicks {
                user: values[0],
                system: values[1],
                idle: values[2],
                nice: values[3],
            });
        } else if values.len() >= 5 {
            let irq_and_steal = values
                .iter()
                .skip(5)
                .take(3)
                .copied()
                .fold(0u64, u64::saturating_add);
            per_core.push(CpuCoreTicks {
                user: values[0],
                nice: values[1],
                system: values[2].saturating_add(irq_and_steal),
                idle: values[3].saturating_add(values[4]),
            });
        }
    }
    CpuTicksSample { per_core }
}

/// Computes global and per-core CPU utilization percentages from two consecutive `CpuTicksSample` snapshots.
///
/// Returns `None` when either sample is empty or the core counts do not match.
pub fn compute_cpu_metrics(
    previous: &CpuTicksSample,
    current: &CpuTicksSample,
) -> Option<CpuMetrics> {
    if previous.per_core.is_empty() || previous.per_core.len() != current.per_core.len() {
        return None;
    }
    let mut per_core_percent = Vec::with_capacity(current.per_core.len());
    let mut total_busy_delta = 0u64;
    let mut total_all_delta = 0u64;

    for (prev, curr) in previous.per_core.iter().zip(current.per_core.iter()) {
        let busy_delta = curr.busy_ticks().saturating_sub(prev.busy_ticks());
        let total_delta = curr.total_ticks().saturating_sub(prev.total_ticks());
        let core_pct = usage_percent(busy_delta, total_delta);
        per_core_percent.push(core_pct);
        total_busy_delta = total_busy_delta.saturating_add(busy_delta);
        total_all_delta = total_all_delta.saturating_add(total_delta);
    }

    let global_percent = usage_percent(total_busy_delta, total_all_delta);
    Some(CpuMetrics {
        global_percent,
        per_core_percent,
    })
}

/// Parses macOS `top -l 1 -n 0` summary output (`CPU usage: X% user, Y% sys, Z% idle`) into global CPU %.
pub fn parse_top_cpu_usage(raw: &str) -> Option<f32> {
    for line in raw.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("CPU usage:") else {
            continue;
        };
        let mut user_pct: Option<f32> = None;
        let mut sys_pct: Option<f32> = None;
        let mut idle_pct: Option<f32> = None;
        for part in rest.split(',') {
            let tokens: Vec<&str> = part.split_whitespace().collect();
            if tokens.len() < 2 {
                continue;
            }
            let Some(num_str) = tokens[0].strip_suffix('%') else {
                continue;
            };
            let Ok(value) = num_str.parse::<f32>() else {
                continue;
            };
            if !value.is_finite() {
                continue;
            }
            match tokens[1] {
                "user" => user_pct = Some(value),
                "sys" => sys_pct = Some(value),
                "idle" => idle_pct = Some(value),
                _ => {}
            }
        }
        if let (Some(user), Some(sys)) = (user_pct, sys_pct) {
            return Some((user + sys).clamp(0.0, 100.0));
        }
        if let Some(idle) = idle_pct {
            return Some((100.0 - idle).clamp(0.0, 100.0));
        }
    }
    None
}

/// Parses macOS `sysctl -n vm.swapusage` output into `(used_bytes, total_bytes)`.
pub fn parse_macos_swap_usage(raw: &str) -> Option<(u64, u64)> {
    let mut total_bytes: Option<u64> = None;
    let mut used_bytes: Option<u64> = None;
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    let mut idx = 0usize;
    while idx + 2 < tokens.len() {
        if tokens[idx + 1] == "=" {
            match tokens[idx] {
                "total" => total_bytes = parse_scaled_bytes_token(tokens[idx + 2]),
                "used" => used_bytes = parse_scaled_bytes_token(tokens[idx + 2]),
                _ => {}
            }
            idx += 3;
        } else {
            idx += 1;
        }
    }
    Some((used_bytes?, total_bytes?))
}

/// Parses a single size token with an optional binary unit suffix (`B`, `K`, `M`, `G`, `T`) into bytes.
fn parse_scaled_bytes_token(token: &str) -> Option<u64> {
    let trimmed = token.trim().trim_end_matches([',', ';']);
    if trimmed.is_empty() {
        return None;
    }
    let last = trimmed.as_bytes().last().copied()?;
    let (num_part, multiplier) = match last.to_ascii_uppercase() {
        b'B' => (&trimmed[..trimmed.len() - 1], 1.0f64),
        b'K' => (&trimmed[..trimmed.len() - 1], KIBIBYTE as f64),
        b'M' => (&trimmed[..trimmed.len() - 1], (KIBIBYTE * KIBIBYTE) as f64),
        b'G' => (
            &trimmed[..trimmed.len() - 1],
            (KIBIBYTE * KIBIBYTE * KIBIBYTE) as f64,
        ),
        b'T' => (
            &trimmed[..trimmed.len() - 1],
            (KIBIBYTE * KIBIBYTE * KIBIBYTE * KIBIBYTE) as f64,
        ),
        b'0'..=b'9' => (trimmed, 1.0f64),
        _ => return None,
    };
    let parsed: f64 = num_part.parse().ok()?;
    if !parsed.is_finite() || parsed < 0.0 {
        return None;
    }
    let scaled = (parsed * multiplier).round();
    if scaled > u64::MAX as f64 {
        Some(u64::MAX)
    } else {
        Some(scaled as u64)
    }
}

/// Parses macOS `hw.memsize`, `vm_stat`, and `vm.swapusage` outputs into `MemoryMetrics`.
///
/// Computes used RAM matching Activity Monitor (`(anonymous - purgeable + wired + compressor) * page_size`)
/// and falls back to `(active + wired + compressor) * page_size` when `Anonymous pages` is absent.
pub fn parse_macos_memory(
    memsize_raw: &str,
    vm_stat_raw: &str,
    swapusage_raw: &str,
) -> Option<MemoryMetrics> {
    let ram_total_bytes: u64 = memsize_raw.trim().parse().ok()?;
    let mut page_size = DEFAULT_MACOS_PAGE_SIZE_BYTES;
    let mut active_pages = 0u64;
    let mut wired_pages = 0u64;
    let mut purgeable_pages = 0u64;
    let mut anonymous_pages = 0u64;
    let mut compressor_pages = 0u64;

    for line in vm_stat_raw.lines() {
        let trimmed = line.trim();
        if let Some(after_prefix) = trimmed.split("page size of ").nth(1)
            && let Some(size_token) = after_prefix.split_whitespace().next()
            && let Ok(parsed_page_size) = size_token.parse::<u64>()
            && parsed_page_size > 0
        {
            page_size = parsed_page_size;
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let Some(count) = value.trim().trim_end_matches('.').parse::<u64>().ok() else {
            continue;
        };
        match key.trim() {
            "Pages active" => active_pages = count,
            "Pages wired down" => wired_pages = count,
            "Pages purgeable" => purgeable_pages = count,
            "Anonymous pages" => anonymous_pages = count,
            "Pages occupied by compressor" => compressor_pages = count,
            _ => {}
        }
    }

    let used_pages = if anonymous_pages > 0 {
        anonymous_pages
            .saturating_sub(purgeable_pages)
            .saturating_add(wired_pages)
            .saturating_add(compressor_pages)
    } else {
        active_pages
            .saturating_add(wired_pages)
            .saturating_add(compressor_pages)
    };
    let ram_used_bytes = used_pages.saturating_mul(page_size).min(ram_total_bytes);

    let (swap_used_bytes, swap_total_bytes) =
        parse_macos_swap_usage(swapusage_raw).unwrap_or((0, 0));

    Some(MemoryMetrics {
        ram_used_bytes,
        ram_total_bytes,
        swap_used_bytes: swap_used_bytes.min(swap_total_bytes),
        swap_total_bytes,
    })
}

/// Parses Linux `/proc/meminfo` output into `MemoryMetrics`.
pub fn parse_linux_meminfo(raw: &str) -> Option<MemoryMetrics> {
    let mut mem_total_kb: Option<u64> = None;
    let mut mem_available_kb: Option<u64> = None;
    let mut mem_free_kb: Option<u64> = None;
    let mut swap_total_kb = 0u64;
    let mut swap_free_kb = 0u64;

    for line in raw.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(kb) = rest
            .split_whitespace()
            .next()
            .and_then(|token| token.parse::<u64>().ok())
        else {
            continue;
        };
        match key.trim() {
            "MemTotal" => mem_total_kb = Some(kb),
            "MemAvailable" => mem_available_kb = Some(kb),
            "MemFree" => mem_free_kb = Some(kb),
            "SwapTotal" => swap_total_kb = kb,
            "SwapFree" => swap_free_kb = kb,
            _ => {}
        }
    }

    let total_kb = mem_total_kb?;
    let available_kb = mem_available_kb.or(mem_free_kb).unwrap_or(0);
    let ram_total_bytes = total_kb.saturating_mul(KIBIBYTE);
    let ram_used_bytes = total_kb
        .saturating_sub(available_kb)
        .saturating_mul(KIBIBYTE);
    let swap_total_bytes = swap_total_kb.saturating_mul(KIBIBYTE);
    let swap_used_bytes = swap_total_kb
        .saturating_sub(swap_free_kb)
        .saturating_mul(KIBIBYTE);

    Some(MemoryMetrics {
        ram_used_bytes,
        ram_total_bytes,
        swap_used_bytes,
        swap_total_bytes,
    })
}

/// Parses `ps -axo rss=,comm=` output, aggregating RSS bytes by process basename and sorting descending.
pub fn parse_ps_memory_by_process(raw: &str, limit: usize) -> Vec<ProcessMemoryEntry> {
    if limit == 0 {
        return Vec::new();
    }
    let mut by_name: BTreeMap<String, u64> = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(split_pos) = trimmed.find(char::is_whitespace) else {
            continue;
        };
        let rss_token = &trimmed[..split_pos];
        let Ok(rss_kb) = rss_token.parse::<u64>() else {
            continue;
        };
        let comm = trimmed[split_pos..].trim();
        if comm.is_empty() {
            continue;
        }
        let basename = comm.rsplit('/').next().unwrap_or(comm).trim();
        if basename.is_empty() {
            continue;
        }
        let display_name: String = basename
            .chars()
            .take(MAX_PROCESS_NAME_DISPLAY_CHARS)
            .collect();
        let rss_bytes = rss_kb.saturating_mul(KIBIBYTE);
        let entry = by_name.entry(display_name).or_insert(0);
        *entry = entry.saturating_add(rss_bytes);
    }

    let mut ranked: Vec<ProcessMemoryEntry> = by_name
        .into_iter()
        .map(|(name, rss_bytes)| ProcessMemoryEntry { name, rss_bytes })
        .collect();
    ranked.sort_by(|a, b| {
        b.rss_bytes
            .cmp(&a.rss_bytes)
            .then_with(|| a.name.cmp(&b.name))
    });
    ranked.truncate(limit);
    ranked
}

/// Parses `df -Pk` output into deduplicated user-facing `StorageVolume` entries, preserving spaces in mount paths.
pub fn parse_df_storage(raw: &str) -> Vec<StorageVolume> {
    let mut seen_mounts: HashSet<String> = HashSet::new();
    let mut volumes = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("Filesystem") {
            continue;
        }
        let Some((filesystem, blocks_kb, available_kb, mount_point)) = parse_df_pk_line(trimmed)
        else {
            continue;
        };
        if blocks_kb == 0 || is_ignored_storage_entry(&filesystem, &mount_point) {
            continue;
        }
        if !seen_mounts.insert(mount_point.clone()) {
            continue;
        }
        let total_bytes = blocks_kb.saturating_mul(KIBIBYTE);
        let available_bytes = available_kb.saturating_mul(KIBIBYTE).min(total_bytes);
        let used_bytes = total_bytes.saturating_sub(available_bytes);
        volumes.push(StorageVolume {
            mount_point,
            used_bytes,
            total_bytes,
        });
    }

    volumes
}

/// Parses a single POSIX `df -Pk` row into `(filesystem, total_kb, available_kb, mount_point)`.
fn parse_df_pk_line(line: &str) -> Option<(String, u64, u64, String)> {
    let mut tokens_with_spans: Vec<(&str, usize, usize)> = Vec::new();
    let bytes = line.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() {
            break;
        }
        let start = idx;
        while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        tokens_with_spans.push((&line[start..idx], start, idx));
    }
    if tokens_with_spans.len() < 6 {
        return None;
    }

    let capacity_idx = tokens_with_spans
        .iter()
        .enumerate()
        .skip(4)
        .find(|(_, (tok, _, _))| tok.ends_with('%'))
        .map(|(pos, _)| pos)?;
    if capacity_idx + 1 >= tokens_with_spans.len() {
        return None;
    }

    let blocks_kb: u64 = tokens_with_spans[capacity_idx - 3].0.parse().ok()?;
    let available_kb: u64 = tokens_with_spans[capacity_idx - 1].0.parse().ok()?;
    let fs_end = tokens_with_spans[capacity_idx - 4].2;
    let filesystem = line[..fs_end].trim().to_string();
    let mount_start = tokens_with_spans[capacity_idx + 1].1;
    let mount_point = line[mount_start..].trim().to_string();
    if mount_point.is_empty() {
        return None;
    }
    Some((filesystem, blocks_kb, available_kb, mount_point))
}

/// Returns `true` for pseudo-filesystems and macOS internal APFS helper mounts hidden from Storage gauges.
fn is_ignored_storage_entry(filesystem: &str, mount_point: &str) -> bool {
    if filesystem.starts_with("map ") || IGNORED_STORAGE_FILESYSTEMS.contains(&filesystem) {
        return true;
    }
    if IGNORED_STORAGE_MOUNT_EXACT.contains(&mount_point) {
        return true;
    }
    IGNORED_STORAGE_MOUNT_PREFIXES
        .iter()
        .any(|prefix| mount_point.starts_with(prefix))
}

/// Semantic color tone applied to Bottom Status Bar segment values per `statusline/README.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatusBarTone {
    /// Healthy / green tier (`ThemeColors::status_running`).
    Green,
    /// Elevated / yellow tier (`ThemeColors::context_warn`).
    Yellow,
    /// Critical / red tier (`ThemeColors::status_error`).
    Red,
    /// Muted / dimmed tier (`ThemeColors::text_muted`) for missing, stale, or unavailable indicators.
    Dim,
    /// Neutral foreground (`ThemeColors::text_secondary`) for active non-threshold indicators.
    Neutral,
}

/// Classifies context window usage (`0..=100`) per `statusline/README.md`: `<60` green, `60–79` yellow, `>=80` red.
pub const fn classify_status_bar_context_tone(percent: u8) -> StatusBarTone {
    if percent < STATUS_BAR_CONTEXT_YELLOW_MIN_PERCENT {
        StatusBarTone::Green
    } else if percent < STATUS_BAR_CONTEXT_RED_MIN_PERCENT {
        StatusBarTone::Yellow
    } else {
        StatusBarTone::Red
    }
}

/// Normalizes a raw `f32` plan quota percentage into a whole `0..=100` integer matching `statusline/README.md` (`RULE-027`).
///
/// Non-finite and non-positive values clamp safely to `0`; values above `100` clamp to `100`.
pub fn normalize_plan_percent(percent: f32) -> u8 {
    if !percent.is_finite() || percent <= 0.0 {
        0
    } else {
        percent.round().clamp(0.0, 100.0) as u8
    }
}

/// Classifies 5-hour or 7-day plan window usage per `statusline/README.md`: `<50` green, `50–79` yellow, `>=80` red.
///
/// Applies `normalize_plan_percent` first so displayed whole percentages and color tones always agree at `.5` boundaries.
pub fn classify_status_bar_plan_tone(percent: f32) -> StatusBarTone {
    let whole = normalize_plan_percent(percent);
    if whole < STATUS_BAR_PLAN_YELLOW_MIN_PERCENT {
        StatusBarTone::Green
    } else if whole < STATUS_BAR_PLAN_RED_MIN_PERCENT {
        StatusBarTone::Yellow
    } else {
        StatusBarTone::Red
    }
}

/// Classifies signed 7-day burn pace per `statusline/README.md`: `>-5` green, `-5..-14` yellow, `<=-15` red (`RULE-027`).
pub const fn classify_status_bar_pace_tone(pace_percent: i32) -> StatusBarTone {
    match classify_pace_mood(pace_percent).load_level() {
        LoadLevel::Normal => StatusBarTone::Green,
        LoadLevel::Elevated => StatusBarTone::Yellow,
        LoadLevel::Critical => StatusBarTone::Red,
    }
}

/// Formats signed burn-rate pace per `statusline/README.md` (`+4%`, `±0%`, `-12%`).
pub fn format_status_bar_pace(pace_percent: i32) -> String {
    if pace_percent > 0 {
        format!("+{pace_percent}%")
    } else if pace_percent < 0 {
        format!("{pace_percent}%")
    } else {
        "\u{00b1}0%".to_string()
    }
}

/// Logical category of one segment projected onto the left side of the Bottom Status Bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatusBarSegmentKind {
    /// Active `agy` session model and optional reasoning effort label (`Gemini 4 Neon·high`).
    Model,
    /// Active Session context window utilization (`ctx 27%`, `ctx 8% 82k`, or dim `ctx --`).
    ContextWindow,
    /// Running subagent count (`⚡ 2`, omitted when `None` or `0`).
    Subagents,
    /// Subtle inline quota pool label (`Gem` or `3P`) rendered dim for multi-pool `agy` quotas.
    QuotaPool,
    /// Five-hour plan quota and optional condensed reset countdown (`5h 32% (3h)` or dim `5h off`).
    FiveHourQuota,
    /// Seven-day plan quota and optional condensed reset countdown (`7d 5% (6d)`).
    SevenDayQuota,
    /// Signed 7-day burn-rate pace delta (`pace +4%`).
    Pace,
    /// Dim `(stale)` indicator shown when the cached usage row is older than 5 minutes.
    StaleIndicator,
    /// Dim `plan n/a` fallback shown when plan segments are enabled but no usage cache is readable.
    PlanUnavailable,
    /// Active Host global CPU utilization (`CPU 34%` or dim `CPU --`).
    SystemCpu,
    /// Active Host physical RAM utilization (`RAM 44%` or dim `RAM --`).
    SystemRam,
    /// Active Host primary storage volume utilization (`Disk 50%` or dim `Disk --`).
    SystemDisk,
}

/// Single rendered telemetry or plan-quota segment inside `StatusBarView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBarSegment {
    /// Segment category for tests and tooltips.
    pub kind: StatusBarSegmentKind,
    /// Leading muted label (for example `"ctx"`, `"5h"`, `"7d"`, `"pace"`), empty for icon/badge segments.
    pub prefix: String,
    /// Primary colored value text (for example `"27%"`, `"⚡ 2"`, `"32%"`, `"+4%"`, `"(stale)"`).
    pub value: String,
    /// Optional dim suffix appended after `value` (for example `"(3h)"`).
    pub suffix: Option<String>,
    /// Semantic color tone applied to `value`.
    pub tone: StatusBarTone,
}

impl StatusBarSegment {
    /// Formats this segment into its compact single-line text representation.
    pub fn display_text(&self) -> String {
        let mut out = String::new();
        if !self.prefix.is_empty() {
            out.push_str(&self.prefix);
            out.push(' ');
        }
        out.push_str(&self.value);
        if let Some(suffix) = self.suffix.as_deref()
            && !suffix.is_empty()
        {
            out.push(' ');
            out.push_str(suffix);
        }
        out
    }
}

/// Right-hand clickable System Monitor live stats group projected onto the Bottom Status Bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBarSystemPill {
    /// Joined compact summary text (`"CPU 34% · RAM 44% · Disk 50%"` or `"CPU -- · RAM -- · Disk --"`).
    pub label: String,
    /// Individual color-coded CPU, RAM, and primary Disk segments rendered inside the clickable control.
    pub metrics: Vec<StatusBarSegment>,
    /// Hover tooltip describing the click action (`⌘S`), active Host context, and Keep Alive state.
    pub tooltip: String,
    /// Highest severity tone across `metrics` (`Red` > `Yellow` > `Green`, or `Dim` when unavailable).
    pub tone: StatusBarTone,
}

/// Pure inputs required to project the Bottom Status Bar view model (`PROG-038`).
#[derive(Debug, Clone, PartialEq)]
pub struct StatusBarInput<'a> {
    /// Active persisted status bar visibility and segment toggles.
    pub settings: StatusBarSettings,
    /// Live context window % and subagent count scraped for the currently active Session.
    pub telemetry: SessionTelemetry,
    /// Latest parsed agent usage cache state for the active Session's Host.
    pub usage: &'a UsageCacheState,
    /// Wall-clock Unix epoch seconds on the usage Host used to evaluate `> 5m` staleness.
    pub now_epoch_secs: i64,
    /// Whether macOS Keep Alive ("Caffeine") is currently enabled.
    pub keep_alive_enabled: bool,
    /// Optional display label of the active Session's Host for System Monitor tooltip clarity.
    pub active_host_label: Option<&'a str>,
    /// Optional latest system metrics snapshot for the active Session's Host (`CPU %`, `RAM %`, `Disk %`).
    pub system_metrics: Option<&'a SystemMetricsSnapshot>,
}

/// Complete pure-Rust view model for one frame of the Bottom Status Bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBarView {
    /// Left-hand ordered telemetry and plan-quota segments joined by ` · `.
    pub segments: Vec<StatusBarSegment>,
    /// Optional right-hand clickable System Monitor stats group.
    pub system_pill: Option<StatusBarSystemPill>,
}

impl StatusBarView {
    /// Joins all visible segments and optional right-hand pill with ` · ` for deterministic testing.
    pub fn plain_text(&self) -> String {
        let mut parts: Vec<String> = self
            .segments
            .iter()
            .map(StatusBarSegment::display_text)
            .collect();
        if let Some(pill) = &self.system_pill {
            parts.push(pill.label.clone());
        }
        parts.join(STATUS_BAR_SEGMENT_SEPARATOR)
    }
}

/// Maps a `LoadLevel` threshold tier to its corresponding `StatusBarTone`.
const fn load_level_to_status_bar_tone(level: LoadLevel) -> StatusBarTone {
    match level {
        LoadLevel::Normal => StatusBarTone::Green,
        LoadLevel::Elevated => StatusBarTone::Yellow,
        LoadLevel::Critical => StatusBarTone::Red,
    }
}

/// Returns the higher-severity `StatusBarTone` between `current` and `candidate` (`Red` > `Yellow` > `Green` > `Neutral` > `Dim`).
const fn max_status_bar_tone(current: StatusBarTone, candidate: StatusBarTone) -> StatusBarTone {
    const fn rank(tone: StatusBarTone) -> u8 {
        match tone {
            StatusBarTone::Dim => 0,
            StatusBarTone::Neutral => 1,
            StatusBarTone::Green => 2,
            StatusBarTone::Yellow => 3,
            StatusBarTone::Red => 4,
        }
    }
    if rank(candidate) > rank(current) {
        candidate
    } else {
        current
    }
}

/// Builds a single CPU, RAM, or Disk `StatusBarSegment` from an optional raw percentage.
///
/// Rounds finite percentages via `normalize_plan_percent` before calling `classify_load_level`
/// so displayed whole percentages and green/yellow/red tones always agree at `.5` boundaries.
fn build_system_metric_segment(
    kind: StatusBarSegmentKind,
    prefix: &str,
    raw_percent: Option<f32>,
) -> StatusBarSegment {
    match raw_percent.filter(|pct| pct.is_finite()) {
        Some(pct) => {
            let whole = normalize_plan_percent(pct);
            StatusBarSegment {
                kind,
                prefix: prefix.to_string(),
                value: format!("{whole}%"),
                suffix: None,
                tone: load_level_to_status_bar_tone(classify_load_level(f32::from(whole))),
            }
        }
        None => StatusBarSegment {
            kind,
            prefix: prefix.to_string(),
            value: "--".to_string(),
            suffix: None,
            tone: StatusBarTone::Dim,
        },
    }
}

/// Selects the active Host's primary storage volume (`"/"` first, falling back to the first non-zero volume).
fn primary_storage_volume(snapshot: &SystemMetricsSnapshot) -> Option<&StorageVolume> {
    snapshot
        .storage
        .iter()
        .find(|vol| vol.mount_point == "/" && vol.total_bytes > 0)
        .or_else(|| snapshot.storage.iter().find(|vol| vol.total_bytes > 0))
}

/// Condenses an optional plan reset countdown string into `Some("(<short>)")` (for example `"3h36m"` -> `"(3h)"`, `"45m"` -> `"(45m)"`), omitting empty or `"now"` values.
fn format_plan_reset_suffix(raw_reset: &str) -> Option<String> {
    let trimmed = raw_reset.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("now") {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let digit_end = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    let condensed = if digit_end > 0
        && let Some(&unit) = bytes.get(digit_end)
        && matches!(unit.to_ascii_lowercase(), b'd' | b'h' | b'm' | b's')
        && digit_end + 1 < bytes.len()
    {
        &trimmed[..=digit_end]
    } else {
        trimmed
    };
    Some(format!("({condensed})"))
}

/// Projects `StatusBarInput` into a `StatusBarView`, returning `None` when `settings.visible == false`.
pub fn project_status_bar(input: &StatusBarInput<'_>) -> Option<StatusBarView> {
    project_status_bar_with_context_and_pool(input, None, None)
}

/// Projects `StatusBarInput` and optional direct `AgySessionContext` metadata into a `StatusBarView`,
/// returning `None` when `settings.visible == false` (`RULE-027`).
///
/// Primary `input.telemetry.context_used_percent` (OSC 7501 or terminal footer) always takes priority
/// over `agy_context.context_used_percent`; compact token suffixes attach only when no conflicting
/// primary percentage overrides the `agy` transcript reading.
pub fn project_status_bar_with_context(
    input: &StatusBarInput<'_>,
    agy_context: Option<&AgySessionContext>,
) -> Option<StatusBarView> {
    project_status_bar_with_context_and_pool(input, agy_context, None)
}

/// Projects `StatusBarInput`, optional `AgySessionContext`, and an optional inline multi-pool quota
/// badge (`"Gem"` / `"3P"`) into a `StatusBarView`, returning `None` when `settings.visible == false`.
pub fn project_status_bar_with_context_and_pool(
    input: &StatusBarInput<'_>,
    agy_context: Option<&AgySessionContext>,
    quota_pool_badge: Option<&str>,
) -> Option<StatusBarView> {
    if !input.settings.visible {
        return None;
    }

    let mut segments = Vec::new();

    if input.settings.show_context_window
        && let Some(model_label) = agy_context
            .and_then(|ctx| ctx.model_label.as_deref())
            .map(str::trim)
            .filter(|label| !label.is_empty())
    {
        segments.push(StatusBarSegment {
            kind: StatusBarSegmentKind::Model,
            prefix: String::new(),
            value: model_label.to_string(),
            suffix: None,
            tone: StatusBarTone::Neutral,
        });
    }

    if input.settings.show_context_window {
        let effective_ctx_pct = input
            .telemetry
            .context_used_percent
            .or_else(|| agy_context.map(|ctx| ctx.context_used_percent));
        match effective_ctx_pct {
            Some(raw_pct) => {
                let pct = raw_pct.min(100);
                let token_suffix = agy_context.and_then(|ctx| {
                    let tokens_match = input.telemetry.context_used_percent.is_none()
                        || input.telemetry.context_used_percent
                            == Some(ctx.context_used_percent.min(100));
                    (tokens_match && !ctx.formatted_tokens.is_empty())
                        .then(|| ctx.formatted_tokens.clone())
                });
                segments.push(StatusBarSegment {
                    kind: StatusBarSegmentKind::ContextWindow,
                    prefix: "ctx".to_string(),
                    value: format!("{pct}%"),
                    suffix: token_suffix,
                    tone: classify_status_bar_context_tone(pct),
                });
            }
            None => {
                segments.push(StatusBarSegment {
                    kind: StatusBarSegmentKind::ContextWindow,
                    prefix: "ctx".to_string(),
                    value: "--".to_string(),
                    suffix: None,
                    tone: StatusBarTone::Dim,
                });
            }
        }
    }

    if input.settings.show_subagents
        && let Some(count) = input.telemetry.active_subagents
        && count > 0
    {
        segments.push(StatusBarSegment {
            kind: StatusBarSegmentKind::Subagents,
            prefix: String::new(),
            value: format!("\u{26a1} {count}"),
            suffix: None,
            tone: StatusBarTone::Neutral,
        });
    }

    if input.settings.needs_usage_cache() {
        match input.usage {
            UsageCacheState::Available(usage) => {
                if let Some(badge) = quota_pool_badge
                    .map(str::trim)
                    .filter(|label| !label.is_empty())
                {
                    segments.push(StatusBarSegment {
                        kind: StatusBarSegmentKind::QuotaPool,
                        prefix: String::new(),
                        value: badge.to_string(),
                        suffix: None,
                        tone: StatusBarTone::Dim,
                    });
                }
                if input.settings.show_5h_quota {
                    match usage.five_hour_window_state() {
                        QuotaWindowState::Active(pct) => {
                            segments.push(StatusBarSegment {
                                kind: StatusBarSegmentKind::FiveHourQuota,
                                prefix: "5h".to_string(),
                                value: format!("{pct}%"),
                                suffix: format_plan_reset_suffix(&usage.five_hour_reset),
                                tone: classify_status_bar_plan_tone(usage.five_hour_percent),
                            });
                        }
                        QuotaWindowState::Disabled => {
                            segments.push(StatusBarSegment {
                                kind: StatusBarSegmentKind::FiveHourQuota,
                                prefix: "5h".to_string(),
                                value: "off".to_string(),
                                suffix: None,
                                tone: StatusBarTone::Dim,
                            });
                        }
                        QuotaWindowState::Unavailable => {
                            segments.push(StatusBarSegment {
                                kind: StatusBarSegmentKind::FiveHourQuota,
                                prefix: "5h".to_string(),
                                value: "--".to_string(),
                                suffix: None,
                                tone: StatusBarTone::Dim,
                            });
                        }
                    }
                }
                if input.settings.show_7d_quota {
                    let pct = normalize_plan_percent(usage.seven_day_percent);
                    segments.push(StatusBarSegment {
                        kind: StatusBarSegmentKind::SevenDayQuota,
                        prefix: "7d".to_string(),
                        value: format!("{pct}%"),
                        suffix: format_plan_reset_suffix(&usage.seven_day_reset),
                        tone: classify_status_bar_plan_tone(usage.seven_day_percent),
                    });
                }
                if input.settings.show_pace {
                    segments.push(StatusBarSegment {
                        kind: StatusBarSegmentKind::Pace,
                        prefix: "pace".to_string(),
                        value: format_status_bar_pace(usage.pace_percent),
                        suffix: None,
                        tone: classify_status_bar_pace_tone(usage.pace_percent),
                    });
                }
                if usage.is_stale(input.now_epoch_secs) {
                    segments.push(StatusBarSegment {
                        kind: StatusBarSegmentKind::StaleIndicator,
                        prefix: String::new(),
                        value: "(stale)".to_string(),
                        suffix: None,
                        tone: StatusBarTone::Dim,
                    });
                }
            }
            UsageCacheState::Missing | UsageCacheState::Unreadable => {
                segments.push(StatusBarSegment {
                    kind: StatusBarSegmentKind::PlanUnavailable,
                    prefix: String::new(),
                    value: "plan n/a".to_string(),
                    suffix: None,
                    tone: StatusBarTone::Dim,
                });
            }
        }
    }

    let system_pill = input.settings.show_system_summary.then(|| {
        let cpu_percent = input
            .system_metrics
            .map(|snapshot| snapshot.cpu.global_percent)
            .filter(|pct| pct.is_finite());
        let ram_percent = input
            .system_metrics
            .filter(|snapshot| snapshot.memory.ram_total_bytes > 0)
            .map(|snapshot| snapshot.memory.ram_percent());
        let disk_percent = input
            .system_metrics
            .and_then(primary_storage_volume)
            .map(StorageVolume::used_percent);

        let metrics = vec![
            build_system_metric_segment(StatusBarSegmentKind::SystemCpu, "CPU", cpu_percent),
            build_system_metric_segment(StatusBarSegmentKind::SystemRam, "RAM", ram_percent),
            build_system_metric_segment(StatusBarSegmentKind::SystemDisk, "Disk", disk_percent),
        ];
        let label = metrics
            .iter()
            .map(StatusBarSegment::display_text)
            .collect::<Vec<_>>()
            .join(STATUS_BAR_SEGMENT_SEPARATOR);
        let tone = metrics.iter().fold(StatusBarTone::Dim, |acc, seg| {
            max_status_bar_tone(acc, seg.tone)
        });

        let host_segment = input
            .active_host_label
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(|label| format!(" \u{00b7} {label}"))
            .unwrap_or_default();
        let keep_alive_label = if input.keep_alive_enabled {
            "Keep Alive On"
        } else {
            "Keep Alive Off"
        };
        let tooltip = format!(
            "System Monitor (\u{2318}S){host_segment} \u{00b7} {keep_alive_label}"
        );

        StatusBarSystemPill {
            label,
            metrics,
            tooltip,
            tone,
        }
    });

    Some(StatusBarView {
        segments,
        system_pill,
    })
}

/// Shared POSIX shell fragment emitting `===USAGE===` from `$OWO_HOME`, `~/.owo`, `~/context`,
/// or legacy usage cache paths, and optionally emitting `===AGY_USAGE===` via `agy usage --json`
/// when the cache is missing, unreadable, or stale (`> USAGE_STALE_THRESHOLD_SECS`) (`RULE-027`).
fn remote_usage_cache_shell_snippet(include_agy_usage_fallback: bool) -> String {
    if !include_agy_usage_fallback {
        return format!(
            "echo '{REMOTE_METRICS_SECTION_USAGE}'; \
            if [ -n \"${{OWO_HOME:-}}\" ] && [ -s \"$OWO_HOME/{OWO_HOME_USAGE_RELATIVE_PATH}\" ]; then \
                cat \"$OWO_HOME/{OWO_HOME_USAGE_RELATIVE_PATH}\" 2>/dev/null; \
            elif [ -s \"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{OWO_HOME_USAGE_RELATIVE_PATH}\" ]; then \
                cat \"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{OWO_HOME_USAGE_RELATIVE_PATH}\" 2>/dev/null; \
            elif [ -s \"$HOME/{PRIMARY_USAGE_CACHE_RELATIVE_PATH}\" ]; then \
                cat \"$HOME/{PRIMARY_USAGE_CACHE_RELATIVE_PATH}\" 2>/dev/null; \
            elif [ -s \"$HOME/{FALLBACK_USAGE_CACHE_RELATIVE_PATH}\" ]; then \
                cat \"$HOME/{FALLBACK_USAGE_CACHE_RELATIVE_PATH}\" 2>/dev/null; \
            elif [ -e \"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{OWO_HOME_USAGE_RELATIVE_PATH}\" ] || [ -e \"$HOME/{PRIMARY_USAGE_CACHE_RELATIVE_PATH}\" ] || [ -e \"$HOME/{FALLBACK_USAGE_CACHE_RELATIVE_PATH}\" ]; then \
                true; \
            else \
                echo '{REMOTE_USAGE_MISSING_SENTINEL}'; \
            fi"
        );
    }

    format!(
        "echo '{REMOTE_METRICS_SECTION_USAGE}'; \
        USAGE_FILE=''; \
        if [ -n \"${{OWO_HOME:-}}\" ] && [ -s \"$OWO_HOME/{OWO_HOME_USAGE_RELATIVE_PATH}\" ]; then \
            USAGE_FILE=\"$OWO_HOME/{OWO_HOME_USAGE_RELATIVE_PATH}\"; \
            cat \"$USAGE_FILE\" 2>/dev/null; \
        elif [ -s \"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{OWO_HOME_USAGE_RELATIVE_PATH}\" ]; then \
            USAGE_FILE=\"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{OWO_HOME_USAGE_RELATIVE_PATH}\"; \
            cat \"$USAGE_FILE\" 2>/dev/null; \
        elif [ -s \"$HOME/{PRIMARY_USAGE_CACHE_RELATIVE_PATH}\" ]; then \
            USAGE_FILE=\"$HOME/{PRIMARY_USAGE_CACHE_RELATIVE_PATH}\"; \
            cat \"$USAGE_FILE\" 2>/dev/null; \
        elif [ -s \"$HOME/{FALLBACK_USAGE_CACHE_RELATIVE_PATH}\" ]; then \
            USAGE_FILE=\"$HOME/{FALLBACK_USAGE_CACHE_RELATIVE_PATH}\"; \
            cat \"$USAGE_FILE\" 2>/dev/null; \
        elif [ -e \"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{OWO_HOME_USAGE_RELATIVE_PATH}\" ] || [ -e \"$HOME/{PRIMARY_USAGE_CACHE_RELATIVE_PATH}\" ] || [ -e \"$HOME/{FALLBACK_USAGE_CACHE_RELATIVE_PATH}\" ]; then \
            true; \
        else \
            echo '{REMOTE_USAGE_MISSING_SENTINEL}'; \
        fi; \
        NEED_AGY_USAGE=1; \
        if [ -n \"$USAGE_FILE\" ]; then \
            USAGE_LINE=$(awk 'NF {{print; exit}}' \"$USAGE_FILE\" 2>/dev/null); \
            U_EPOCH=$(printf '%s' \"$USAGE_LINE\" | awk -F '\\t' 'NF >= 6 && $1 ~ /^[0-9]+$/ && $2 != \"\" && $4 != \"\" && $6 != \"\" {{print $1; exit}}'); \
            if [ -n \"$U_EPOCH\" ]; then \
                NOW_EPOCH=$(date +%s 2>/dev/null); \
                case \"$NOW_EPOCH\" in \
                    ''|*[!0-9]*) NEED_AGY_USAGE=1 ;; \
                    *) if [ $((NOW_EPOCH - U_EPOCH)) -le {USAGE_STALE_THRESHOLD_SECS} ]; then NEED_AGY_USAGE=0; fi ;; \
                esac; \
            fi; \
        fi; \
        if [ \"$NEED_AGY_USAGE\" = \"1\" ]; then \
            echo '{REMOTE_METRICS_SECTION_AGY_USAGE}'; \
            AGY_BIN=$(command -v agy 2>/dev/null || true); \
            if [ -z \"$AGY_BIN\" ]; then \
                for cand in \"$HOME/.local/bin/agy\" \"$HOME/.gemini/antigravity-cli/bin/agy\" /opt/homebrew/bin/agy /usr/local/bin/agy; do \
                    if [ -x \"$cand\" ]; then AGY_BIN=\"$cand\"; break; fi; \
                done; \
            fi; \
            if [ -n \"$AGY_BIN\" ]; then \"$AGY_BIN\" usage --json 2>/dev/null || true; fi; \
        fi"
    )
}

/// Builds a remote POSIX shell fragment emitting `===AGY_CONTEXT===` with the latest model-turn
/// token JSON object for `active_cwd`, safely single-quote escaping `active_cwd` as `sys.argv[1]`.
fn remote_agy_context_shell_snippet(active_cwd: &str) -> String {
    let quoted_cwd = shell_single_quote(active_cwd);
    let python_script = format!(
        r#"import json,os,sys
cwd=os.path.expanduser(sys.argv[1]).rstrip("/") or "/"
try: canon_cwd=os.path.realpath(cwd)
except OSError: canon_cwd=cwd
home=os.path.expanduser("~")
idx_path=os.path.join(home,".gemini","antigravity-cli","cache","last_conversations.json")
try:
    with open(idx_path,"r",encoding="utf-8") as f: data=json.load(f)
except Exception: sys.exit(0)
if not isinstance(data,dict): sys.exit(0)
cid=data.get(cwd) or data.get(canon_cwd)
if not isinstance(cid,str):
    for k,v in data.items():
        if not isinstance(k,str) or not isinstance(v,str): continue
        nk=k.rstrip("/") or "/"
        if nk==cwd or nk==canon_cwd:
            cid=v; break
        try:
            if os.path.realpath(k)==canon_cwd:
                cid=v; break
        except OSError: pass
if not isinstance(cid,str) or not cid or "/" in cid or "\\" in cid or ".." in cid: sys.exit(0)
tp=os.path.join(home,".gemini","antigravity-cli","brain",cid,".system_generated","logs","transcript.jsonl")
try:
    with open(tp,"rb") as f:
        f.seek(0,2); sz=f.tell()
        f.seek(max(0,sz-{AGY_TRANSCRIPT_TAIL_BYTES}))
        tail=f.read().decode("utf-8","replace")
except Exception: sys.exit(0)
for line in reversed(tail.splitlines()):
    s=line.strip()
    if not s.startswith("{{"): continue
    try: obj=json.loads(s)
    except Exception: continue
    if isinstance(obj,dict) and isinstance(obj.get("input_tokens"),(int,float)) and not isinstance(obj.get("input_tokens"),bool):
        out={{"input_tokens":int(obj["input_tokens"])}}
        cr=obj.get("cache_read_tokens")
        if isinstance(cr,(int,float)) and not isinstance(cr,bool): out["cache_read_tokens"]=int(cr)
        m=obj.get("model")
        if isinstance(m,str): out["model"]=m
        print(json.dumps(out)); break"#
    );
    format!(
        "echo '{REMOTE_METRICS_SECTION_AGY_CONTEXT}'; python3 -c '{python_script}' {quoted_cwd} 2>/dev/null || true"
    )
}

/// Shared POSIX shell fragment unconditionally emitting `===AGY_USAGE===` via `agy usage --json`.
fn remote_agy_usage_unconditional_shell_snippet() -> String {
    format!(
        "echo '{REMOTE_METRICS_SECTION_AGY_USAGE}'; \
        AGY_BIN=$(command -v agy 2>/dev/null || true); \
        if [ -z \"$AGY_BIN\" ]; then \
            for cand in \"$HOME/.local/bin/agy\" \"$HOME/.gemini/antigravity-cli/bin/agy\" /opt/homebrew/bin/agy /usr/local/bin/agy; do \
                if [ -x \"$cand\" ]; then AGY_BIN=\"$cand\"; break; fi; \
            done; \
        fi; \
        if [ -n \"$AGY_BIN\" ]; then \"$AGY_BIN\" usage --json 2>/dev/null || true; fi"
    )
}

/// Builds a minimal POSIX shell script executed over SSH to read only remote wall-clock epoch and `usage.txt`.
pub fn build_remote_usage_cache_script() -> String {
    build_remote_usage_cache_script_with_options(None, false)
}

/// Builds a single-round-trip POSIX shell script over SSH reading remote epoch, `usage.txt`,
/// optional throttled `agy usage --json` fallback, and optional `agy` transcript context for `active_cwd`.
pub fn build_remote_usage_cache_script_with_options(
    active_cwd: Option<&str>,
    include_agy_usage_fallback: bool,
) -> String {
    let mut script = format!(
        "echo '{REMOTE_METRICS_SECTION_EPOCH}'; date +%s 2>/dev/null; {}",
        remote_usage_cache_shell_snippet(include_agy_usage_fallback)
    );
    if let Some(cwd) = active_cwd.map(str::trim).filter(|dir| !dir.is_empty()) {
        script.push_str("; ");
        script.push_str(&remote_agy_context_shell_snippet(cwd));
    }
    script
}

/// Builds a provider-isolated remote POSIX shell probe reading strictly the requested `QuotaProvider`.
///
/// `QuotaProvider::Claude` reads only `usage.txt`; `QuotaProvider::Antigravity` queries `agy usage --json`
/// unconditionally (never suppressed by a fresh Claude `usage.txt`) plus optional transcript context;
/// `QuotaProvider::Codex` and `QuotaProvider::None` emit only the Host wall-clock epoch.
pub fn build_remote_usage_cache_script_for_provider(
    active_cwd: Option<&str>,
    provider: QuotaProvider,
    include_agy_usage: bool,
) -> String {
    let mut script = format!("echo '{REMOTE_METRICS_SECTION_EPOCH}'; date +%s 2>/dev/null");
    match provider {
        QuotaProvider::Claude => {
            script.push_str("; ");
            script.push_str(&remote_usage_cache_shell_snippet(false));
        }
        QuotaProvider::Antigravity => {
            if include_agy_usage {
                script.push_str("; ");
                script.push_str(&remote_agy_usage_unconditional_shell_snippet());
            }
            if let Some(cwd) = active_cwd.map(str::trim).filter(|dir| !dir.is_empty()) {
                script.push_str("; ");
                script.push_str(&remote_agy_context_shell_snippet(cwd));
            }
        }
        QuotaProvider::Codex | QuotaProvider::None => {}
    }
    script
}

/// Parses the `===USAGE===` section from a delimited remote probe payload (`RULE-027`).
fn parse_usage_cache_section(sections: &BTreeMap<&str, String>) -> UsageCacheState {
    let usage_raw = sections
        .get(REMOTE_METRICS_SECTION_USAGE)
        .map(|body| body.trim())
        .unwrap_or("");
    if !sections.contains_key(REMOTE_METRICS_SECTION_USAGE)
        || usage_raw == REMOTE_USAGE_MISSING_SENTINEL
    {
        UsageCacheState::Missing
    } else if let Some(parsed) = parse_usage_tsv(usage_raw) {
        UsageCacheState::Available(parsed)
    } else {
        UsageCacheState::Unreadable
    }
}

/// Parses the optional `===AGY_USAGE===` section from a delimited remote probe payload (`RULE-027`).
fn parse_remote_agy_usage_section(
    sections: &BTreeMap<&str, String>,
    epoch_secs: i64,
) -> (bool, Option<AgentUsageMetrics>, Option<AgyQuotaSnapshot>) {
    match sections.get(REMOTE_METRICS_SECTION_AGY_USAGE) {
        None => (false, None, None),
        Some(body) => {
            let snapshot = parse_agy_usage_pools_json(body, epoch_secs);
            let default_usage = snapshot
                .as_ref()
                .and_then(select_default_agy_quota_pool)
                .map(|pool| pool.usage.clone());
            (true, default_usage, snapshot)
        }
    }
}

/// Parsed output of a single-round-trip remote Status Bar usage and `agy` context SSH probe.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteUsageProbeResult {
    /// Parsed `usage.txt` cache state from `===USAGE===`.
    pub usage_cache: UsageCacheState,
    /// Remote Host wall-clock Unix epoch seconds from `===EPOCH===` (or local fallback).
    pub epoch_secs: i64,
    /// `true` when the remote shell emitted `===AGY_USAGE===` (so the 60 s per-Host throttle records an attempt).
    pub agy_usage_attempted: bool,
    /// Parsed default-pool `agy usage --json` metrics when `===AGY_USAGE===` contained a valid quota payload.
    pub agy_usage: Option<AgentUsageMetrics>,
    /// Parsed multi-pool `agy usage --json` snapshot when `===AGY_USAGE===` contained a valid quota payload.
    pub agy_quota: Option<AgyQuotaSnapshot>,
    /// Parsed direct `agy` session transcript context from `===AGY_CONTEXT===`, when available.
    pub agy_context: Option<AgySessionContext>,
}

/// Parsed output of a remote `⌘S` System Monitor probe including optional `===AGY_USAGE===` fallback data.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteMetricsProbeResult {
    /// Complete parsed System Monitor snapshot (with `agent_usage` reflecting `===USAGE===`).
    pub snapshot: SystemMetricsSnapshot,
    /// `true` when the remote shell emitted `===AGY_USAGE===` (so the 60 s per-Host throttle records an attempt).
    pub agy_usage_attempted: bool,
    /// Parsed default-pool `agy usage --json` metrics when `===AGY_USAGE===` contained a valid quota payload.
    pub agy_usage: Option<AgentUsageMetrics>,
    /// Parsed multi-pool `agy usage --json` snapshot when `===AGY_USAGE===` contained a valid quota payload.
    pub agy_quota: Option<AgyQuotaSnapshot>,
}

/// Parses the lightweight `build_remote_usage_cache_script` output into `(UsageCacheState, epoch_secs)`.
pub fn parse_collected_usage_output(raw: &str, fallback_epoch_secs: i64) -> (UsageCacheState, i64) {
    let parsed = parse_collected_usage_and_context_output(raw, fallback_epoch_secs);
    (parsed.usage_cache, parsed.epoch_secs)
}

/// Parses `build_remote_usage_cache_script_with_options` output into `RemoteUsageProbeResult`.
pub fn parse_collected_usage_and_context_output(
    raw: &str,
    fallback_epoch_secs: i64,
) -> RemoteUsageProbeResult {
    let sections = split_delimited_sections(raw);
    let epoch_secs = sections
        .get(REMOTE_METRICS_SECTION_EPOCH)
        .and_then(|body| body.trim().parse::<i64>().ok())
        .unwrap_or(fallback_epoch_secs);
    let usage_cache = parse_usage_cache_section(&sections);
    let (agy_usage_attempted, agy_usage, agy_quota) =
        parse_remote_agy_usage_section(&sections, epoch_secs);
    let agy_context = sections
        .get(REMOTE_METRICS_SECTION_AGY_CONTEXT)
        .and_then(|body| parse_agy_transcript_context(body));
    RemoteUsageProbeResult {
        usage_cache,
        epoch_secs,
        agy_usage_attempted,
        agy_usage,
        agy_quota,
        agy_context,
    }
}

/// Builds the batched POSIX shell script executed over SSH to collect all System Monitor metrics in one round trip.
///
/// When `include_cpu_delta` is `true`, emits two per-core tick samples separated by
/// `SYSTEM_MONITOR_INITIAL_CPU_SAMPLE_MS` so the first render on a newly selected Host displays
/// immediate per-core CPU percentages. Falls back to `top -l 1` on Darwin only when Mach ticks are unavailable.
pub fn build_remote_metrics_collection_script(include_cpu_delta: bool) -> String {
    build_remote_metrics_collection_script_with_agy(include_cpu_delta, false)
}

/// Builds the batched System Monitor remote shell script with optional throttled `agy usage --json` fallback.
pub fn build_remote_metrics_collection_script_with_agy(
    include_cpu_delta: bool,
    include_agy_usage_fallback: bool,
) -> String {
    build_remote_metrics_collection_script_with_agy_mode(
        include_cpu_delta,
        include_agy_usage_fallback,
        false,
    )
}

/// Builds the batched System Monitor remote shell script with optional unconditional `agy usage --json` collection
/// so `⌘R` and `Antigravity` sessions refresh both Claude `usage.txt` and Antigravity pools independently.
pub fn build_remote_metrics_collection_script_with_agy_mode(
    include_cpu_delta: bool,
    include_agy_usage: bool,
    unconditional_agy_usage: bool,
) -> String {
    let usage_snippet = if include_agy_usage && unconditional_agy_usage {
        format!(
            "{}; {}",
            remote_usage_cache_shell_snippet(false),
            remote_agy_usage_unconditional_shell_snippet()
        )
    } else {
        remote_usage_cache_shell_snippet(include_agy_usage)
    };
    let sleep_secs = format!(
        "{:.3}",
        SYSTEM_MONITOR_INITIAL_CPU_SAMPLE_MS as f64 / 1_000.0
    );
    let second_cpu_block = if include_cpu_delta {
        format!(
            "if [ -n \"$CPU1\" ]; then sleep {sleep_secs}; echo '{REMOTE_METRICS_SECTION_CPU_TICKS_2}'; sample_cpu; fi;"
        )
    } else {
        String::new()
    };

    format!(
        "sample_cpu() {{ \
            if [ \"$OS_NAME\" = \"Darwin\" ]; then \
                python3 -c 'import ctypes; lib=ctypes.CDLL(\"/usr/lib/libSystem.B.dylib\"); \
lib.vm_deallocate.argtypes=[ctypes.c_uint,ctypes.c_void_p,ctypes.c_size_t]; \
lib.mach_port_deallocate.argtypes=[ctypes.c_uint,ctypes.c_uint]; \
task=ctypes.c_uint.in_dll(lib,\"mach_task_self_\").value; \
host=lib.mach_host_self(); ncpu=ctypes.c_uint(0); info=ctypes.POINTER(ctypes.c_uint)(); cnt=ctypes.c_uint(0); \
kr=lib.host_processor_info(host,2,ctypes.byref(ncpu),ctypes.byref(info),ctypes.byref(cnt)); \
lib.mach_port_deallocate(task,host); \
n=min(ncpu.value,cnt.value//4) if kr==0 and info else 0; \
[print(f\"cpu{{i}} {{info[i*4]}} {{info[i*4+1]}} {{info[i*4+2]}} {{info[i*4+3]}}\") for i in range(n)]; \
(lib.vm_deallocate(task,ctypes.cast(info,ctypes.c_void_p).value,cnt.value*ctypes.sizeof(ctypes.c_uint)) if kr==0 and info else None)' 2>/dev/null; \
            elif [ -r /proc/stat ]; then \
                grep '^cpu[0-9]' /proc/stat 2>/dev/null; \
            fi; \
        }}; \
        OS_NAME=$(uname -s 2>/dev/null || echo Unknown); \
        echo '{REMOTE_METRICS_SECTION_EPOCH}'; date +%s 2>/dev/null; \
        echo '{REMOTE_METRICS_SECTION_OS}'; echo \"$OS_NAME\"; \
        CPU1=$(sample_cpu); \
        echo '{REMOTE_METRICS_SECTION_CPU_TICKS_1}'; [ -n \"$CPU1\" ] && printf '%s\\n' \"$CPU1\"; \
        {second_cpu_block} \
        if [ \"$OS_NAME\" = \"Darwin\" ]; then \
            if [ -z \"$CPU1\" ]; then \
                echo '{REMOTE_METRICS_SECTION_TOP_CPU}'; top -l 1 -n 0 -stats pid 2>/dev/null | grep '^CPU usage:' | head -n 1; \
            fi; \
            echo '{REMOTE_METRICS_SECTION_MEMSIZE}'; sysctl -n hw.memsize 2>/dev/null; \
            echo '{REMOTE_METRICS_SECTION_SWAPUSAGE}'; sysctl -n vm.swapusage 2>/dev/null; \
            echo '{REMOTE_METRICS_SECTION_VM_STAT}'; vm_stat 2>/dev/null; \
        else \
            echo '{REMOTE_METRICS_SECTION_MEMINFO}'; cat /proc/meminfo 2>/dev/null; \
        fi; \
        echo '{REMOTE_METRICS_SECTION_PS}'; ps -axo rss=,comm= 2>/dev/null; \
        echo '{REMOTE_METRICS_SECTION_DF}'; df -Pk 2>/dev/null; \
        {usage_snippet}"
    )
}

/// Splits delimited collector output into a map from section header marker to section body text.
fn split_delimited_sections(raw: &str) -> BTreeMap<&str, String> {
    let mut sections: BTreeMap<&str, String> = BTreeMap::new();
    let mut current: Option<&str> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        let matched_header = match trimmed {
            REMOTE_METRICS_SECTION_EPOCH => Some(REMOTE_METRICS_SECTION_EPOCH),
            REMOTE_METRICS_SECTION_OS => Some(REMOTE_METRICS_SECTION_OS),
            REMOTE_METRICS_SECTION_CPU_TICKS_1 => Some(REMOTE_METRICS_SECTION_CPU_TICKS_1),
            REMOTE_METRICS_SECTION_CPU_TICKS_2 => Some(REMOTE_METRICS_SECTION_CPU_TICKS_2),
            REMOTE_METRICS_SECTION_TOP_CPU => Some(REMOTE_METRICS_SECTION_TOP_CPU),
            REMOTE_METRICS_SECTION_MEMSIZE => Some(REMOTE_METRICS_SECTION_MEMSIZE),
            REMOTE_METRICS_SECTION_SWAPUSAGE => Some(REMOTE_METRICS_SECTION_SWAPUSAGE),
            REMOTE_METRICS_SECTION_VM_STAT => Some(REMOTE_METRICS_SECTION_VM_STAT),
            REMOTE_METRICS_SECTION_MEMINFO => Some(REMOTE_METRICS_SECTION_MEMINFO),
            REMOTE_METRICS_SECTION_PS => Some(REMOTE_METRICS_SECTION_PS),
            REMOTE_METRICS_SECTION_DF => Some(REMOTE_METRICS_SECTION_DF),
            REMOTE_METRICS_SECTION_USAGE => Some(REMOTE_METRICS_SECTION_USAGE),
            REMOTE_METRICS_SECTION_AGY_USAGE => Some(REMOTE_METRICS_SECTION_AGY_USAGE),
            REMOTE_METRICS_SECTION_AGY_CONTEXT => Some(REMOTE_METRICS_SECTION_AGY_CONTEXT),
            _ => None,
        };
        if let Some(header) = matched_header {
            current = Some(header);
            sections.entry(header).or_default();
        } else if let Some(header) = current {
            let body = sections.entry(header).or_default();
            body.push_str(line);
            body.push('\n');
        }
    }
    sections
}

/// Parses a complete delimited remote metrics payload into a `SystemMetricsSnapshot`.
///
/// Fails with `CoreError::Backend` when no CPU, memory, process, or storage metric sections were present.
pub fn parse_collected_metrics_output(
    host_id: HostId,
    raw: &str,
    previous_cpu_ticks: Option<&CpuTicksSample>,
    fallback_epoch_secs: i64,
) -> Result<SystemMetricsSnapshot, CoreError> {
    parse_collected_metrics_output_with_agy(host_id, raw, previous_cpu_ticks, fallback_epoch_secs)
        .map(|probe| probe.snapshot)
}

/// Parses a complete delimited remote metrics payload along with optional `===AGY_USAGE===` fallback data.
pub fn parse_collected_metrics_output_with_agy(
    host_id: HostId,
    raw: &str,
    previous_cpu_ticks: Option<&CpuTicksSample>,
    fallback_epoch_secs: i64,
) -> Result<RemoteMetricsProbeResult, CoreError> {
    let sections = split_delimited_sections(raw);
    let has_metric_section = [
        REMOTE_METRICS_SECTION_CPU_TICKS_1,
        REMOTE_METRICS_SECTION_TOP_CPU,
        REMOTE_METRICS_SECTION_MEMSIZE,
        REMOTE_METRICS_SECTION_MEMINFO,
        REMOTE_METRICS_SECTION_PS,
        REMOTE_METRICS_SECTION_DF,
    ]
    .iter()
    .any(|key| sections.contains_key(*key));
    if !has_metric_section {
        return Err(CoreError::backend(
            "parse_collected_metrics_output",
            "remote metrics payload contained no recognized CPU, memory, process, or storage sections",
        ));
    }

    let section_str = |key: &str| -> &str { sections.get(key).map(String::as_str).unwrap_or("") };

    let collected_at_epoch_secs = section_str(REMOTE_METRICS_SECTION_EPOCH)
        .trim()
        .parse::<i64>()
        .unwrap_or(fallback_epoch_secs);

    let os_name = section_str(REMOTE_METRICS_SECTION_OS).trim();
    let ticks_1 = parse_cpu_ticks(section_str(REMOTE_METRICS_SECTION_CPU_TICKS_1));
    let ticks_2 = parse_cpu_ticks(section_str(REMOTE_METRICS_SECTION_CPU_TICKS_2));

    let (cpu, raw_cpu_ticks) = if !ticks_1.per_core.is_empty() && !ticks_2.per_core.is_empty() {
        let computed = compute_cpu_metrics(&ticks_1, &ticks_2).unwrap_or_default();
        (computed, Some(ticks_2))
    } else if !ticks_1.per_core.is_empty() {
        let computed = previous_cpu_ticks
            .and_then(|prev| compute_cpu_metrics(prev, &ticks_1))
            .unwrap_or_else(|| {
                let global =
                    parse_top_cpu_usage(section_str(REMOTE_METRICS_SECTION_TOP_CPU)).unwrap_or(0.0);
                CpuMetrics {
                    global_percent: global,
                    per_core_percent: vec![0.0; ticks_1.per_core.len()],
                }
            });
        (computed, Some(ticks_1))
    } else {
        let global =
            parse_top_cpu_usage(section_str(REMOTE_METRICS_SECTION_TOP_CPU)).unwrap_or(0.0);
        (
            CpuMetrics {
                global_percent: global,
                per_core_percent: Vec::new(),
            },
            None,
        )
    };

    let memory = if os_name.eq_ignore_ascii_case("Darwin")
        || !section_str(REMOTE_METRICS_SECTION_MEMSIZE)
            .trim()
            .is_empty()
    {
        parse_macos_memory(
            section_str(REMOTE_METRICS_SECTION_MEMSIZE),
            section_str(REMOTE_METRICS_SECTION_VM_STAT),
            section_str(REMOTE_METRICS_SECTION_SWAPUSAGE),
        )
    } else {
        parse_linux_meminfo(section_str(REMOTE_METRICS_SECTION_MEMINFO))
    }
    .unwrap_or_default();

    let top_processes = parse_ps_memory_by_process(
        section_str(REMOTE_METRICS_SECTION_PS),
        DEFAULT_TOP_MEMORY_PROCESS_LIMIT,
    );
    let storage = parse_df_storage(section_str(REMOTE_METRICS_SECTION_DF));

    let agent_usage = parse_usage_cache_section(&sections);
    let (agy_usage_attempted, agy_usage, agy_quota) =
        parse_remote_agy_usage_section(&sections, collected_at_epoch_secs);

    Ok(RemoteMetricsProbeResult {
        snapshot: SystemMetricsSnapshot {
            host_id,
            collected_at_epoch_secs,
            cpu,
            memory,
            top_processes,
            storage,
            agent_usage,
            raw_cpu_ticks,
        },
        agy_usage_attempted,
        agy_usage,
        agy_quota,
    })
}

/// Direct context fill, token count, and compact model display label parsed from an `agy` transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgySessionContext {
    /// Rounded percentage of the model's context window currently filled (`0..=100`).
    pub context_used_percent: u8,
    /// Total prompt context tokens (`input_tokens + cache_read_tokens`) from the latest model turn.
    pub context_tokens: u64,
    /// Compact human-readable token count (`999`, `82k`, `268k`, `1.2M`).
    pub formatted_tokens: String,
    /// Optional formatted model and effort label (for example `"Gemini 4 Neon·high"`).
    pub model_label: Option<String>,
}

/// Returns `true` when `year` is a proleptic Gregorian leap year.
const fn is_gregorian_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Returns the number of calendar days in `(year, month)` for `month` in `1..=12`.
const fn days_in_gregorian_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_gregorian_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Converts a validated Gregorian `(year, month, day)` date into signed days since `1970-01-01`.
const fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let adjusted_year = if month <= 2 { year - 1 } else { year };
    let era = if adjusted_year >= 0 {
        adjusted_year
    } else {
        adjusted_year - 399
    } / 400;
    let yoe = (adjusted_year - era * 400) as u64;
    let shifted_month = if month > 2 { month - 3 } else { month + 9 } as u64;
    let doy = (153 * shifted_month + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Parses an RFC-3339 timestamp (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`) into Unix epoch seconds.
pub fn parse_rfc3339_utc_epoch(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let bytes = s.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }

    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: u32 = s.get(11..13)?.parse().ok()?;
    let minute: u32 = s.get(14..16)?.parse().ok()?;
    let second: u32 = s.get(17..19)?.parse().ok()?;

    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_gregorian_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }

    let mut tz_pos = 19usize;
    if bytes.get(tz_pos) == Some(&b'.') {
        tz_pos += 1;
        let frac_start = tz_pos;
        while tz_pos < bytes.len() && bytes[tz_pos].is_ascii_digit() {
            tz_pos += 1;
        }
        if tz_pos == frac_start {
            return None;
        }
    }

    let tz_offset_secs: i64 = match bytes.get(tz_pos) {
        Some(b'Z' | b'z') if tz_pos + 1 == bytes.len() => 0,
        Some(sign @ (b'+' | b'-')) if tz_pos + 6 == bytes.len() && bytes[tz_pos + 3] == b':' => {
            let off_hours: i64 = s.get(tz_pos + 1..tz_pos + 3)?.parse().ok()?;
            let off_mins: i64 = s.get(tz_pos + 4..tz_pos + 6)?.parse().ok()?;
            if !(0..=23).contains(&off_hours) || !(0..=59).contains(&off_mins) {
                return None;
            }
            let magnitude =
                off_hours * (SECS_PER_HOUR as i64) + off_mins * (SECS_PER_MINUTE as i64);
            if *sign == b'+' { magnitude } else { -magnitude }
        }
        _ => return None,
    };

    let days = days_from_civil(year, month, day);
    let day_secs = i64::from(hour) * (SECS_PER_HOUR as i64)
        + i64::from(minute) * (SECS_PER_MINUTE as i64)
        + i64::from(second.min(59));
    days.checked_mul(SECS_PER_DAY as i64)?
        .checked_add(day_secs)?
        .checked_sub(tz_offset_secs)
}

/// Formats a quota reset timestamp relative to `now_epoch_secs` using the 2-largest-units format
/// from `statusline/README.md` (`6d12h`, `6d`, `3h43m`, `3h`, `12m`, `<1m`, `now`, or `""` when unset/epoch).
pub fn format_reset_countdown(reset_epoch_secs: Option<i64>, now_epoch_secs: i64) -> String {
    let Some(reset_epoch) = reset_epoch_secs.filter(|&ts| ts > AGY_USAGE_EPOCH_MIN_VALID_SECS)
    else {
        return String::new();
    };
    let remaining = reset_epoch.saturating_sub(now_epoch_secs);
    if remaining <= 0 {
        return "now".to_string();
    }
    let rem = remaining as u64;
    if rem < SECS_PER_MINUTE {
        return "<1m".to_string();
    }
    let days = rem / SECS_PER_DAY;
    let hours = (rem % SECS_PER_DAY) / SECS_PER_HOUR;
    let minutes = (rem % SECS_PER_HOUR) / SECS_PER_MINUTE;
    if days > 0 {
        if hours > 0 {
            format!("{days}d{hours}h")
        } else {
            format!("{days}d")
        }
    } else if hours > 0 {
        if minutes > 0 {
            format!("{hours}h{minutes}m")
        } else {
            format!("{hours}h")
        }
    } else {
        format!("{minutes}m")
    }
}

/// Parsed single quota window bucket extracted from an `agy usage --json` group.
enum ParsedAgyBucket {
    /// Active bucket with clamped `remaining_fraction` (`0.0..=1.0`) and optional reset UTC epoch.
    Active {
        /// Remaining fraction (`0.0..=1.0`).
        remaining: f64,
        /// Optional parsed UTC reset epoch.
        reset_epoch: Option<i64>,
    },
    /// Bucket explicitly marked `"disabled": true` by the provider.
    Disabled,
}

/// Classifies an `agy usage --json` group into `AgyQuotaPoolKind` using group name and bucket IDs.
fn classify_agy_quota_pool(group_name: &str, bucket_ids: &[&str]) -> AgyQuotaPoolKind {
    let lower_name = group_name.to_ascii_lowercase();
    let is_third_party = lower_name.contains("claude")
        || lower_name.contains("gpt")
        || lower_name.contains("3p")
        || lower_name.contains("openai")
        || bucket_ids.iter().any(|id| {
            let lower = id.to_ascii_lowercase();
            lower.contains("3p") || lower.contains("claude") || lower.contains("gpt")
        });
    if is_third_party {
        return AgyQuotaPoolKind::ThirdParty;
    }
    let is_gemini = lower_name.contains("gemini")
        || bucket_ids
            .iter()
            .any(|id| id.to_ascii_lowercase().contains("gemini"));
    if is_gemini {
        return AgyQuotaPoolKind::Gemini;
    }
    AgyQuotaPoolKind::Other
}

/// Classifies an `agy` model identifier or formatted display label into its expected `AgyQuotaPoolKind`.
fn classify_agy_model_pool_kind(active_model: &str) -> Option<AgyQuotaPoolKind> {
    let lower = active_model.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let is_openai_reasoning = lower
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(|token| matches!(token, "o1" | "o3" | "o4"));
    if lower.contains("claude")
        || lower.contains("gpt")
        || lower.contains("openai")
        || is_openai_reasoning
    {
        return Some(AgyQuotaPoolKind::ThirdParty);
    }
    if lower.contains("gemini") {
        return Some(AgyQuotaPoolKind::Gemini);
    }
    None
}

/// Computes the lowest active remaining fraction (`0.0..=1.0`) for default-pool ranking, ignoring disabled windows.
fn pool_min_active_remaining(pool: &AgyQuotaPool) -> f64 {
    let seven_day_rem = (1.0 - (f64::from(pool.usage.seven_day_percent) / 100.0)).clamp(0.0, 1.0);
    if pool.usage.five_hour_disabled {
        seven_day_rem
    } else {
        let five_hour_rem =
            (1.0 - (f64::from(pool.usage.five_hour_percent) / 100.0)).clamp(0.0, 1.0);
        five_hour_rem.min(seven_day_rem)
    }
}

/// Selects the default single pool from `snapshot` when no active model hint is known
/// (prefers real non-epoch reset timestamps and highest active utilization).
fn select_default_agy_quota_pool(snapshot: &AgyQuotaSnapshot) -> Option<&AgyQuotaPool> {
    let mut best: Option<&AgyQuotaPool> = None;
    for candidate in &snapshot.pools {
        let should_replace = match best {
            None => true,
            Some(current) => {
                if candidate.has_real_reset != current.has_real_reset {
                    candidate.has_real_reset
                } else {
                    let cand_min = pool_min_active_remaining(candidate);
                    let curr_min = pool_min_active_remaining(current);
                    cand_min < curr_min
                        || (cand_min == curr_min
                            && candidate.usage.seven_day_percent > current.usage.seven_day_percent)
                }
            }
        };
        if should_replace {
            best = Some(candidate);
        }
    }
    best
}

/// Selects the `AgyQuotaPool` matching `active_model` (`Claude`/`GPT`/`o1`/`o3`/`o4` -> `3P`,
/// `Gemini` -> `Gem`), falling back to `Gemini` or the first pool when unknown.
pub fn select_agy_quota_pool_for_model<'a>(
    snapshot: &'a AgyQuotaSnapshot,
    active_model: Option<&str>,
) -> Option<&'a AgyQuotaPool> {
    if snapshot.pools.is_empty() {
        return None;
    }
    if let Some(target_kind) = active_model.and_then(classify_agy_model_pool_kind)
        && let Some(matched) = snapshot.pools.iter().find(|pool| pool.kind == target_kind)
    {
        return Some(matched);
    }
    snapshot
        .pools
        .iter()
        .find(|pool| pool.kind == AgyQuotaPoolKind::Gemini)
        .or_else(|| snapshot.pools.first())
}

/// Parses `agy usage --json` stdout into a multi-pool `AgyQuotaSnapshot` relative to `now_epoch_secs`.
///
/// Preserves every quota pool (`Gemini`, `ThirdParty`, etc.) and explicitly records `"disabled": true`
/// buckets as `QuotaWindowState::Disabled` without synthesizing `0%` used.
pub fn parse_agy_usage_pools_json(
    raw_json: &str,
    now_epoch_secs: i64,
) -> Option<AgyQuotaSnapshot> {
    let trimmed = raw_json.trim();
    if trimmed.is_empty() {
        return None;
    }
    let root = parse_json(trimmed).ok()?;
    if let Some(status) = root.get("status").and_then(JsonValue::as_str)
        && status != "SUCCESS"
    {
        return None;
    }
    let groups = root
        .get("command")?
        .get("data")?
        .get("groups")?
        .as_array()?;

    let mut pools = Vec::new();
    for group in groups {
        let Some(buckets) = group.get("buckets").and_then(JsonValue::as_array) else {
            continue;
        };
        let group_name = group
            .get("name")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let mut bucket_ids: Vec<&str> = Vec::new();
        let mut five_hour: Option<ParsedAgyBucket> = None;
        let mut weekly: Option<ParsedAgyBucket> = None;

        for bucket in buckets {
            if let Some(id) = bucket.get("id").and_then(JsonValue::as_str) {
                bucket_ids.push(id);
            }
            let Some(window) = bucket.get("window").and_then(JsonValue::as_str) else {
                continue;
            };
            let disabled = bucket
                .get("disabled")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            let parsed_bucket = if disabled {
                ParsedAgyBucket::Disabled
            } else {
                let Some(remaining) = bucket.get("remaining_fraction").and_then(JsonValue::as_f64)
                else {
                    continue;
                };
                let reset_epoch = bucket
                    .get("reset_time")
                    .and_then(JsonValue::as_str)
                    .and_then(parse_rfc3339_utc_epoch);
                ParsedAgyBucket::Active {
                    remaining: remaining.clamp(0.0, 1.0),
                    reset_epoch,
                }
            };
            match window {
                "5h" => five_hour = Some(parsed_bucket),
                "weekly" => weekly = Some(parsed_bucket),
                _ => {}
            }
        }

        let Some(weekly_bucket) = weekly else {
            continue;
        };
        let (seven_day_used, seven_day_reset_epoch, seven_day_state) = match weekly_bucket {
            ParsedAgyBucket::Active {
                remaining,
                reset_epoch,
            } => {
                let used = ((1.0 - remaining) * 100.0).clamp(0.0, 100.0);
                (
                    used,
                    reset_epoch,
                    QuotaWindowState::Active(normalize_plan_percent(used as f32)),
                )
            }
            ParsedAgyBucket::Disabled => (0.0, None, QuotaWindowState::Disabled),
        };
        let (five_hour_used, five_hour_reset_epoch, five_hour_disabled, five_hour_state) =
            match five_hour {
                Some(ParsedAgyBucket::Active {
                    remaining,
                    reset_epoch,
                }) => {
                    let used = ((1.0 - remaining) * 100.0).clamp(0.0, 100.0);
                    (
                        used,
                        reset_epoch,
                        false,
                        QuotaWindowState::Active(normalize_plan_percent(used as f32)),
                    )
                }
                Some(ParsedAgyBucket::Disabled) => (0.0, None, true, QuotaWindowState::Disabled),
                None => (0.0, None, true, QuotaWindowState::Unavailable),
            };

        let has_real_reset = five_hour_reset_epoch
            .is_some_and(|ts| ts > AGY_USAGE_EPOCH_MIN_VALID_SECS)
            || seven_day_reset_epoch.is_some_and(|ts| ts > AGY_USAGE_EPOCH_MIN_VALID_SECS);
        let five_hour_reset = format_reset_countdown(five_hour_reset_epoch, now_epoch_secs);
        let seven_day_reset = format_reset_countdown(seven_day_reset_epoch, now_epoch_secs);
        let pace_percent = match seven_day_reset_epoch
            .filter(|&ts| ts > AGY_USAGE_EPOCH_MIN_VALID_SECS)
        {
            Some(reset_7d_epoch) => {
                let remaining_secs = reset_7d_epoch.saturating_sub(now_epoch_secs);
                let elapsed_secs = SECS_PER_WEEK
                    .saturating_sub(remaining_secs)
                    .clamp(0, SECS_PER_WEEK);
                let expected_used = (elapsed_secs as f64 / SECS_PER_WEEK as f64) * 100.0;
                (expected_used - seven_day_used).round() as i32
            }
            None => 0,
        };
        let kind = classify_agy_quota_pool(&group_name, &bucket_ids);
        pools.push(AgyQuotaPool {
            kind,
            name: group_name,
            five_hour_state,
            seven_day_state,
            usage: AgentUsageMetrics {
                epoch_secs: now_epoch_secs,
                five_hour_percent: five_hour_used as f32,
                five_hour_reset,
                seven_day_percent: seven_day_used as f32,
                seven_day_reset,
                pace_percent,
                five_hour_disabled,
            },
            has_real_reset,
        });
    }

    if pools.is_empty() {
        return None;
    }
    Some(AgyQuotaSnapshot {
        epoch_secs: now_epoch_secs,
        pools,
    })
}

/// Parses `agy usage --json` stdout into `AgentUsageMetrics` relative to `now_epoch_secs`.
///
/// Prefers the active quota group whose buckets carry real non-epoch `reset_time` timestamps and
/// lowest active `remaining_fraction`, falling back to the first valid group when all groups are unused.
pub fn parse_agy_usage_json(raw_json: &str, now_epoch_secs: i64) -> Option<AgentUsageMetrics> {
    let snapshot = parse_agy_usage_pools_json(raw_json, now_epoch_secs)?;
    select_default_agy_quota_pool(&snapshot).map(|pool| pool.usage.clone())
}

/// Parses leading `(major, minor)` version numbers separated by `-` or `.` from a model suffix.
fn parse_model_major_minor(suffix: &str) -> Option<(u32, u32)> {
    let bytes = suffix.as_bytes();
    let major_end = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if major_end == 0 {
        return None;
    }
    let major: u32 = suffix.get(0..major_end)?.parse().ok()?;
    let minor = match bytes.get(major_end) {
        Some(b'-' | b'.') => {
            let rest = suffix.get(major_end + 1..)?;
            let minor_end = rest
                .as_bytes()
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
            if minor_end > 0 {
                rest.get(0..minor_end)?.parse().ok().unwrap_or(0)
            } else {
                0
            }
        }
        _ => 0,
    };
    Some((major, minor))
}

/// Returns the model context window size in tokens for an `agy` transcript `model` identifier.
pub fn agy_context_window_for_model(model: Option<&str>) -> u64 {
    let Some(raw) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return AGY_CONTEXT_WINDOW_DEFAULT;
    };
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("gemini-") {
        return AGY_CONTEXT_WINDOW_DEFAULT;
    }
    if let Some(version_suffix) = lower
        .strip_prefix("claude-opus-")
        .or_else(|| lower.strip_prefix("claude-sonnet-"))
        && let Some((major, minor)) = parse_model_major_minor(version_suffix)
    {
        if major >= 5 || (major == 4 && minor >= 6) {
            return AGY_CONTEXT_WINDOW_CLAUDE_1M;
        }
        return AGY_CONTEXT_WINDOW_CLAUDE_200K;
    }
    if lower.starts_with("claude-") {
        return AGY_CONTEXT_WINDOW_CLAUDE_200K;
    }
    AGY_CONTEXT_WINDOW_DEFAULT
}

/// Formats a token count per `statusline/README.md` (`<1000` raw, rounded `k`, 1-decimal `M`).
pub fn format_compact_tokens(tokens: u64) -> String {
    if tokens < TOKENS_PER_THOUSAND {
        format!("{tokens}")
    } else if tokens >= TOKENS_PROMOTE_TO_MILLION_THRESHOLD {
        format!("{:.1}M", tokens as f64 / TOKENS_PER_MILLION as f64)
    } else {
        let thousands = ((tokens as f64) / TOKENS_PER_THOUSAND as f64).round() as u64;
        format!("{thousands}k")
    }
}

/// Formats an `agy` transcript model identifier into a compact Status Bar label
/// (for example `"gemini-4-neon-high"` -> `"Gemini 4 Neon·high"`, `"claude-opus-5-5-high"` -> `"Claude Opus 5.5·high"`).
pub fn format_agy_model_label(raw_model: &str) -> Option<String> {
    let trimmed = raw_model.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts: Vec<&str> = trimmed
        .split('-')
        .filter(|segment| !segment.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    let effort = if parts.len() >= 2
        && let Some(&last) = parts.last()
        && AGY_MODEL_EFFORT_SUFFIXES
            .iter()
            .any(|suffix| suffix.eq_ignore_ascii_case(last))
    {
        parts.pop().map(str::to_ascii_lowercase)
    } else {
        None
    };

    let mut display_words: Vec<String> = Vec::with_capacity(parts.len());
    let mut idx = 0usize;
    while idx < parts.len() {
        let token = parts[idx];
        let is_short_digits = token.len() <= 2 && token.bytes().all(|b| b.is_ascii_digit());
        if is_short_digits
            && let Some(&next) = parts.get(idx + 1)
            && next.len() <= 2
            && next.bytes().all(|b| b.is_ascii_digit())
        {
            display_words.push(format!("{token}.{next}"));
            idx += 2;
            continue;
        }
        display_words.push(format_model_word(token));
        idx += 1;
    }

    let base = display_words.join(" ");
    if base.is_empty() {
        return None;
    }
    match effort {
        Some(level) => Some(format!("{base}\u{00b7}{level}")),
        None => Some(base),
    }
}

/// Title-cases one model token while preserving uppercase acronyms (`GPT`) and numeric versions.
fn format_model_word(token: &str) -> String {
    if token.eq_ignore_ascii_case("gpt") {
        return "GPT".to_string();
    }
    let mut chars = token.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(token.len());
    out.push(first.to_ascii_uppercase());
    for ch in chars {
        out.push(ch.to_ascii_lowercase());
    }
    out
}

/// Parses the trailing slice of an `agy` `transcript.jsonl` log bottom-up for the latest model turn
/// carrying numeric `input_tokens` (plus optional `cache_read_tokens` and `model`), safely skipping
/// empty lines and any truncated partial head line produced by tail-byte reads.
pub fn parse_agy_transcript_context(tail_jsonl: &str) -> Option<AgySessionContext> {
    for line in tail_jsonl.lines().rev() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(value) = parse_json(trimmed) else {
            continue;
        };
        let Some(input_tokens) = value.get("input_tokens").and_then(JsonValue::as_u64) else {
            continue;
        };
        let cache_read_tokens = value
            .get("cache_read_tokens")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0);
        let context_tokens = input_tokens.saturating_add(cache_read_tokens);
        let model = value.get("model").and_then(JsonValue::as_str);
        let window = agy_context_window_for_model(model);
        let context_used_percent = ((context_tokens as f64 / window as f64) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u8;
        return Some(AgySessionContext {
            context_used_percent,
            context_tokens,
            formatted_tokens: format_compact_tokens(context_tokens),
            model_label: model.and_then(format_agy_model_label),
        });
    }
    None
}

/// Normalizes a POSIX workspace path by trimming trailing slashes while preserving root `"/"`.
fn normalize_workspace_path_key(path: &str) -> &str {
    let trimmed = path.trim().trim_end_matches('/');
    if trimmed.is_empty() && path.trim().starts_with('/') {
        "/"
    } else {
        trimmed
    }
}

/// Returns `true` when `conversation_id` is a safe single path segment (ASCII alphanumeric, `-`, `_`).
fn is_safe_agy_conversation_id(conversation_id: &str) -> bool {
    !conversation_id.is_empty()
        && conversation_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Resolves the `agy` conversation UUID for `cwd` from `last_conversations.json`, matching raw paths,
/// normalized paths without trailing slashes, `canonical_cwd`, and canonicalized index keys (`PROG-038`).
pub fn resolve_agy_conversation_id_from_map<F>(
    index_json: &str,
    cwd: &str,
    canonical_cwd: Option<&str>,
    canonicalize: F,
) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    let normalized_cwd = normalize_workspace_path_key(cwd);
    if normalized_cwd.is_empty() {
        return None;
    }
    let normalized_canon = canonical_cwd.map(normalize_workspace_path_key);
    let parsed = parse_json(index_json.trim()).ok()?;
    let map = parsed.as_object()?;

    for candidate_key in [Some(cwd.trim()), Some(normalized_cwd), normalized_canon]
        .into_iter()
        .flatten()
    {
        if let Some(cid) = map.get(candidate_key).and_then(JsonValue::as_str)
            && is_safe_agy_conversation_id(cid)
        {
            return Some(cid.to_string());
        }
    }

    for (key, value) in map {
        let Some(cid) = value.as_str().filter(|id| is_safe_agy_conversation_id(id)) else {
            continue;
        };
        let norm_key = normalize_workspace_path_key(key);
        if norm_key == normalized_cwd || normalized_canon == Some(norm_key) {
            return Some(cid.to_string());
        }
        if let Some(target_canon) = normalized_canon
            && let Some(key_canon) = canonicalize(key)
            && normalize_workspace_path_key(&key_canon) == target_canon
        {
            return Some(cid.to_string());
        }
    }
    None
}

/// Reads the trailing `AGY_TRANSCRIPT_TAIL_BYTES` of the active `agy` conversation transcript under `home_dir`
/// for `cwd`, resolving symlink aliases via `fs::canonicalize`.
pub fn load_agy_session_context_from_home(home_dir: &Path, cwd: &str) -> Option<AgySessionContext> {
    let trimmed_cwd = cwd.trim();
    if trimmed_cwd.is_empty() {
        return None;
    }
    let index_path = home_dir.join(AGY_LAST_CONVERSATIONS_RELATIVE_PATH);
    let index_json = fs::read_to_string(index_path).ok()?;
    let canonical_cwd = fs::canonicalize(trimmed_cwd)
        .ok()
        .and_then(|path| path.to_str().map(ToString::to_string));
    let conversation_id = resolve_agy_conversation_id_from_map(
        &index_json,
        trimmed_cwd,
        canonical_cwd.as_deref(),
        |key| {
            fs::canonicalize(key)
                .ok()
                .and_then(|path| path.to_str().map(ToString::to_string))
        },
    )?;

    let transcript_path = home_dir
        .join(AGY_BRAIN_RELATIVE_PATH)
        .join(&conversation_id)
        .join(AGY_TRANSCRIPT_LOG_RELATIVE_PATH);
    let mut file = File::open(transcript_path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let tail_start = file_len.saturating_sub(AGY_TRANSCRIPT_TAIL_BYTES as u64);
    file.seek(SeekFrom::Start(tail_start)).ok()?;
    let mut bytes = Vec::with_capacity(
        usize::try_from(file_len.saturating_sub(tail_start))
            .unwrap_or(AGY_TRANSCRIPT_TAIL_BYTES)
            .min(AGY_TRANSCRIPT_TAIL_BYTES),
    );
    file.take(AGY_TRANSCRIPT_TAIL_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    let tail_text = String::from_utf8_lossy(&bytes);
    parse_agy_transcript_context(&tail_text)
}

/// Per-Host in-memory throttle state ensuring `agy usage --json` runs at most once every
/// `AGY_USAGE_POLL_COOLDOWN_SECS` (60 s) per Host while deduplicating overlapping polls.
#[derive(Debug, Clone, Default)]
struct CachedAgyUsageEntry {
    /// Local wall-clock epoch seconds when `agy usage --json` was last attempted on this Host.
    last_attempt_epoch_secs: Option<i64>,
    /// Most recently parsed single-pool `AgentUsageMetrics` from `agy usage --json` on this Host.
    metrics: Option<AgentUsageMetrics>,
    /// Most recently parsed multi-pool `AgyQuotaSnapshot` from `agy usage --json` on this Host.
    snapshot: Option<AgyQuotaSnapshot>,
    /// `true` while a background thread is actively running an `agy usage --json` probe for this Host.
    in_flight: bool,
}

/// Pure per-Host throttle and cache state machine for `agy usage --json` fallback polls (`PROG-038`).
#[derive(Debug, Clone, Default)]
pub struct AgyUsageThrottleCache {
    /// Cached cooldown and quota rows keyed by registered `HostId`.
    by_host: BTreeMap<HostId, CachedAgyUsageEntry>,
}

impl AgyUsageThrottleCache {
    /// Attempts to claim the per-Host 60 s `agy usage --json` probe slot at `now_epoch_secs`.
    ///
    /// Returns `true` when no probe is currently in-flight and at least `AGY_USAGE_POLL_COOLDOWN_SECS`
    /// have elapsed since the previous attempt on `host_id`.
    pub fn try_begin_probe(&mut self, host_id: &HostId, now_epoch_secs: i64) -> bool {
        let entry = self.by_host.entry(host_id.clone()).or_default();
        if entry.in_flight {
            return false;
        }
        if let Some(last) = entry.last_attempt_epoch_secs
            && now_epoch_secs.saturating_sub(last) < AGY_USAGE_POLL_COOLDOWN_SECS
        {
            return false;
        }
        entry.in_flight = true;
        true
    }

    /// Completes an in-flight probe slot on `host_id`.
    ///
    /// Records `last_attempt_epoch_secs = Some(now_epoch_secs)` only when `agy_attempted` is `true`
    /// so a fresh `usage.txt` read never consumes the 60 s fallback cooldown.
    pub fn finish_probe(
        &mut self,
        host_id: &HostId,
        agy_attempted: bool,
        metrics: Option<AgentUsageMetrics>,
        now_epoch_secs: i64,
    ) {
        let entry = self.by_host.entry(host_id.clone()).or_default();
        entry.in_flight = false;
        if agy_attempted {
            entry.last_attempt_epoch_secs = Some(now_epoch_secs);
            if let Some(parsed) = metrics {
                entry.metrics = Some(parsed);
            }
        }
    }

    /// Completes an in-flight probe slot on `host_id` with a multi-pool `AgyQuotaSnapshot`.
    pub fn finish_probe_snapshot(
        &mut self,
        host_id: &HostId,
        agy_attempted: bool,
        snapshot: Option<AgyQuotaSnapshot>,
        now_epoch_secs: i64,
    ) {
        let entry = self.by_host.entry(host_id.clone()).or_default();
        entry.in_flight = false;
        if agy_attempted {
            entry.last_attempt_epoch_secs = Some(now_epoch_secs);
            if let Some(parsed) = snapshot {
                if let Some(default_pool) = select_default_agy_quota_pool(&parsed) {
                    entry.metrics = Some(default_pool.usage.clone());
                }
                entry.snapshot = Some(parsed);
            }
        }
    }

    /// Releases an in-flight probe slot without recording a cooldown attempt (used on early exit or SSH error).
    pub fn cancel_probe(&mut self, host_id: &HostId) {
        if let Some(entry) = self.by_host.get_mut(host_id) {
            entry.in_flight = false;
        }
    }

    /// Returns the most recently cached `AgentUsageMetrics` obtained from `agy usage --json` for `host_id`.
    pub fn cached_metrics(&self, host_id: &HostId) -> Option<&AgentUsageMetrics> {
        self.by_host
            .get(host_id)
            .and_then(|entry| entry.metrics.as_ref())
    }

    /// Returns the most recently cached multi-pool `AgyQuotaSnapshot` obtained from `agy usage --json` for `host_id`.
    pub fn cached_snapshot(&self, host_id: &HostId) -> Option<&AgyQuotaSnapshot> {
        self.by_host
            .get(host_id)
            .and_then(|entry| entry.snapshot.as_ref())
    }

    /// Clears the 60 s fallback probe cooldown for `host_id` so the next manual refresh can re-probe `agy usage --json` immediately,
    /// while preserving any last-known cached `AgentUsageMetrics` and active `in_flight` guard.
    pub fn clear_host_cooldown(&mut self, host_id: &HostId) {
        if let Some(entry) = self.by_host.get_mut(host_id) {
            entry.last_attempt_epoch_secs = None;
        }
    }

    /// Clears the 60 s fallback probe cooldown across all Hosts so an explicit refresh can re-probe `agy usage --json` immediately,
    /// while preserving any last-known cached `AgentUsageMetrics` and active `in_flight` guards.
    pub fn clear_all_cooldowns(&mut self) {
        for entry in self.by_host.values_mut() {
            entry.last_attempt_epoch_secs = None;
        }
    }
}
