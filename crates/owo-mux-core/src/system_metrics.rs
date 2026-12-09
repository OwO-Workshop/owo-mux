use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
#[cfg(target_os = "macos")]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use crate::agent_detect::DetectedAgentKind;
use crate::daily_audit::StatusBarAuditPill;
use crate::domain::{HostId, SessionTelemetry};
use crate::error::CoreError;
use crate::host_config::{parse_toml_string, strip_toml_comment};
use crate::input::shell_single_quote;
use crate::json::{JsonValue, parse_json};
use crate::session_persistence::{ensure_private_directory, write_text_file_atomic};
use crate::settings::StatusBarSettings;
use crate::telemetry::merge_session_telemetry;
use crate::terminal::ProgramStatusState;
use crate::terminal_bridge::{
    OWO_TOKEN_ALERT_HEX, OWO_TOKEN_HAPPY_HEX, OWO_TOKEN_IDLE_HEX, OWO_TOKEN_WORKING_HEX,
};
use crate::tmux_control::validate_pane_id;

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
/// Relative path under `$OWO_HOME` holding the unified per-agent TOML usage cache.
const OWO_HOME_USAGE_TOML_RELATIVE_PATH: &str = "cache/usage.toml";
/// Primary relative path under `$HOME` checked for unified per-agent TOML usage cache data.
const PRIMARY_USAGE_TOML_CACHE_RELATIVE_PATH: &str = "context/cache/usage.toml";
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
/// Delimiter marking the direct Codex CLI `rollout-*.jsonl` numeric telemetry section.
const REMOTE_METRICS_SECTION_CODEX_TELEMETRY: &str = "===CODEX_TELEMETRY===";
/// Delimiter marking the direct Claude Code JSONL fallback context section.
const REMOTE_METRICS_SECTION_CLAUDE_CONTEXT: &str = "===CLAUDE_CONTEXT===";
/// Delimiter marking the direct Gemini CLI chat JSON fallback context section.
const REMOTE_METRICS_SECTION_GEMINI_CONTEXT: &str = "===GEMINI_CONTEXT===";
/// Delimiter marking the direct Grok Build (`~/.grok/sessions`) fallback context section.
const REMOTE_METRICS_SECTION_GROK_CONTEXT: &str = "===GROK_CONTEXT===";
/// Sentinel emitted in the remote `===USAGE===` section when neither cache path exists.
const REMOTE_USAGE_MISSING_SENTINEL: &str = "__OWO_MUX_USAGE_MISSING__";
/// Minimum character length accepted for an `agy` `--conversation=<UUID>` identifier (`PROG-051`).
const AGY_CONVERSATION_UUID_MIN_LEN: usize = 8;
/// Maximum character length accepted for an `agy` `--conversation=<UUID>` identifier (`PROG-051`).
const AGY_CONVERSATION_UUID_MAX_LEN: usize = 64;
/// Relative directory under `$HOME` storing Codex CLI rollout JSONL logs (`PROG-051`).
const CODEX_SESSIONS_RELATIVE_PATH: &str = ".codex/sessions";
/// Bounded leading bytes inspected from a Codex rollout file to match `session_meta.payload.cwd` (`PROG-051`).
const CODEX_HEAD_SCAN_BYTES: usize = 65_536;
/// Upper bound in bytes when widening a Codex rollout tail scan past large `function_call_output` lines (`PROG-051`).
const CODEX_ROLLOUT_MAX_TAIL_BYTES: usize = 512 * 1024;
/// Baseline system-prompt token offset subtracted by `codex-rs` when computing remaining/used context % (`PROG-051`).
const CODEX_BASELINE_TOKENS: u64 = 12_000;
/// Maximum number of most recently modified Codex rollout files inspected per probe (`PROG-051`).
const CODEX_MAX_RECENT_ROLLOUTS: usize = 12;
/// Maximum directory depth walked beneath `~/.codex/sessions` (`YYYY/MM/DD/rollout-*.jsonl`) (`PROG-051`).
const CODEX_MAX_WALK_DEPTH: usize = 4;
/// Relative directory under `$HOME` storing Claude Code per-project JSONL transcripts (`PROG-051`).
const CLAUDE_PROJECTS_RELATIVE_PATH: &str = ".claude/projects";
/// Relative directory under `$HOME` storing Gemini CLI per-project chat JSON logs (`PROG-051`).
const GEMINI_TMP_RELATIVE_PATH: &str = ".gemini/tmp";
/// Upper bound in bytes accepted when reading a Grok Build `summary.json` file (`64 KiB`) (`PROG-051`).
const MAX_GROK_SUMMARY_FILE_BYTES: u64 = 64 * 1024;
/// Known Grok Build 1M-token context window (`grok-4.3`, `grok-4.20`).
const GROK_CONTEXT_WINDOW_1M: u64 = 1_000_000;
/// Known Grok Build 500k-token context window (`grok-4.5`, `grok-4.6`, `grok-4.7`).
const GROK_CONTEXT_WINDOW_500K: u64 = 500_000;
/// Known Grok Build 256k-token context window (`grok-build-0.1`).
const GROK_CONTEXT_WINDOW_256K: u64 = 256_000;
/// Upper bound in bytes accepted when reading a Gemini CLI chat JSON document (`4 MiB`) (`PROG-051`).
const MAX_GEMINI_CHAT_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Minimum cooldown in seconds between `agy usage --json` fallback polls per Host so 10 s / 1 s UI timers never spam quota RPCs (`PROG-051`).
pub const AGY_USAGE_POLL_COOLDOWN_SECS: i64 = 60;
/// Maximum number of trailing bytes read from an `agy` session `transcript.jsonl` log (`64 KiB`, initial window before stepping up) (`PROG-051`).
pub const AGY_TRANSCRIPT_TAIL_BYTES: usize = 65_536;
/// Upper bound in bytes when stepping up an `agy` or `claude` transcript tail scan past large trailing tool results (`1 MiB`) (`PROG-051`).
const TRANSCRIPT_MAX_TAIL_BYTES: usize = 1024 * 1024;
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
        DetectedAgentKind::GeminiCli
        | DetectedAgentKind::Grok
        | DetectedAgentKind::Kimi
        | DetectedAgentKind::OpenCli
        | DetectedAgentKind::Shell => QuotaProvider::None,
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
    /// `true` when the 5-hour rolling window was omitted/blank in the usage cache (`renders 5h --`).
    pub five_hour_unavailable: bool,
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
        } else if self.five_hour_unavailable {
            QuotaWindowState::Unavailable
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

/// Resolves ordered unified per-agent `usage.toml` candidate paths honoring `$OWO_HOME`, `~/.owo`, and `~/context`.
///
/// When `explicit_override` is `Some`, returns only that configured path so a misconfigured or unsafe
/// override fails closed rather than silently falling back to default paths.
pub fn usage_toml_cache_candidate_paths_with_env(
    owo_home_env: Option<&str>,
    home_dir: &Path,
    explicit_override: Option<&Path>,
) -> Vec<PathBuf> {
    if let Some(explicit) = explicit_override {
        return vec![explicit.to_path_buf()];
    }
    let mut candidates = Vec::with_capacity(3);
    let mut push_unique = |candidate: PathBuf| {
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    };
    if let Some(owo_home) = sanitize_owo_home_env(owo_home_env) {
        push_unique(owo_home.join(OWO_HOME_USAGE_TOML_RELATIVE_PATH));
    }
    push_unique(
        home_dir
            .join(CANONICAL_OWO_HOME_DIR_NAME)
            .join(OWO_HOME_USAGE_TOML_RELATIVE_PATH),
    );
    push_unique(home_dir.join(PRIMARY_USAGE_TOML_CACHE_RELATIVE_PATH));
    candidates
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
/// Accepts a blank `5h%` field when `7d%` is valid (`five_hour_unavailable = true`, `five_hour_percent = 0.0`
/// so `PartialEq` remains reflexive). Returns `None` when fewer than 6 tab-separated fields exist,
/// required numeric fields fail to parse, or percentage values are non-finite. Strips control characters from reset strings.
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
    let five_hour_raw = fields[1].trim();
    let (five_hour_percent, five_hour_unavailable) = if five_hour_raw.is_empty() {
        (0.0, true)
    } else {
        let parsed: f32 = five_hour_raw.parse().ok()?;
        if !parsed.is_finite() {
            return None;
        }
        (parsed.clamp(0.0, 100.0), false)
    };
    let seven_day_percent: f32 = fields[3].trim().parse().ok()?;
    let pace_percent: i32 = fields[5].trim().parse().ok()?;
    if !seven_day_percent.is_finite() {
        return None;
    }
    Some(AgentUsageMetrics {
        epoch_secs,
        five_hour_percent,
        five_hour_reset: sanitize_usage_reset_field(fields[2]),
        seven_day_percent: seven_day_percent.clamp(0.0, 100.0),
        seven_day_reset: sanitize_usage_reset_field(fields[4]),
        pace_percent,
        five_hour_disabled: false,
        five_hour_unavailable,
    })
}

/// Returns `true` when `raw` declares a `[<section>]` TOML table header.
fn toml_has_section(raw: &str, section: &str) -> bool {
    raw.lines().any(|line| {
        let trimmed = strip_toml_comment(line).trim();
        trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .is_some_and(|name| name.trim() == section)
    })
}

/// Parses one per-agent section (e.g. `[claude]`, `[codex]`, `[agy]`, `[gemini]`, `[grok]`) from a
/// unified `usage.toml` cache file. Enforces strict per-section isolation so keys from other agents
/// never bleed into `section`.
pub fn parse_usage_toml_section(raw: &str, section: &str) -> Option<AgentUsageMetrics> {
    let mut in_target_section = false;
    let mut saw_target_section = false;
    let mut epoch_secs: Option<i64> = None;
    let mut five_hour_percent: Option<f32> = None;
    let mut five_hour_reset = String::new();
    let mut five_hour_disabled = false;
    let mut seven_day_percent: Option<f32> = None;
    let mut seven_day_reset = String::new();
    let mut pace_percent: i32 = 0;

    for (idx, line) in raw.lines().enumerate() {
        let stripped = strip_toml_comment(line).trim();
        if stripped.is_empty() {
            continue;
        }
        if let Some(header) = stripped
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            if header.starts_with('[') || header.ends_with(']') {
                in_target_section = false;
                continue;
            }
            in_target_section = header.trim() == section;
            if in_target_section {
                saw_target_section = true;
            }
            continue;
        }
        if !in_target_section {
            continue;
        }
        let (raw_key, raw_val) = stripped.split_once('=')?;
        let key = raw_key.trim();
        let val = raw_val.trim();
        let line_num = idx + 1;
        match key {
            "epoch_secs" => {
                epoch_secs = Some(val.parse::<i64>().ok()?);
            }
            "five_hour_percent" => {
                if val.is_empty() || val == "\"\"" || val == "''" {
                    five_hour_percent = None;
                } else {
                    let parsed: f32 = val.parse().ok()?;
                    if !parsed.is_finite() {
                        return None;
                    }
                    five_hour_percent = Some(parsed.clamp(0.0, 100.0));
                }
            }
            "five_hour_reset" => {
                let parsed = parse_toml_string(val, line_num).ok()?;
                five_hour_reset = sanitize_usage_reset_field(&parsed);
            }
            "five_hour_disabled" => {
                five_hour_disabled = match val {
                    "true" => true,
                    "false" => false,
                    _ => return None,
                };
            }
            "seven_day_percent" => {
                let parsed: f32 = val.parse().ok()?;
                if !parsed.is_finite() {
                    return None;
                }
                seven_day_percent = Some(parsed.clamp(0.0, 100.0));
            }
            "seven_day_reset" => {
                let parsed = parse_toml_string(val, line_num).ok()?;
                seven_day_reset = sanitize_usage_reset_field(&parsed);
            }
            "pace_percent" => {
                pace_percent = val.parse::<i32>().ok()?;
            }
            _ => {}
        }
    }

    if !saw_target_section {
        return None;
    }
    let epoch_secs = epoch_secs?;
    let seven_day_percent = seven_day_percent?;
    let (five_hour_percent_val, five_hour_unavailable) = match five_hour_percent {
        Some(pct) => (pct, false),
        None => (0.0, !five_hour_disabled),
    };
    Some(AgentUsageMetrics {
        epoch_secs,
        five_hour_percent: five_hour_percent_val,
        five_hour_reset,
        seven_day_percent,
        seven_day_reset,
        pace_percent,
        five_hour_disabled,
        five_hour_unavailable,
    })
}

/// Parses either a per-agent `usage.toml` section or (strictly for `"claude"`) a legacy `usage.txt` TSV row.
fn parse_usage_cache_text(raw: &str, section: &str) -> Option<AgentUsageMetrics> {
    if let Some(parsed) = parse_usage_toml_section(raw, section) {
        return Some(parsed);
    }
    if section == "claude" {
        return parse_usage_tsv(raw);
    }
    None
}

/// Reads and parses the first readable usage cache from `toml_candidates` (preferring `[section]`)
/// then `tsv_candidates` (for `"claude"` fallback) using `O_NOFOLLOW`, regular-file `fstat`, and bounded reads (`RULE-027`).
fn load_usage_cache_from_toml_and_tsv(
    toml_candidates: &[PathBuf],
    tsv_candidates: &[PathBuf],
    section: &str,
) -> UsageCacheState {
    let mut saw_existing_file = false;
    for path in toml_candidates {
        match read_usage_cache_file_hardened(path) {
            Ok(Some(contents)) => {
                if let Some(parsed) = parse_usage_toml_section(&contents, section) {
                    return UsageCacheState::Available(parsed);
                }
                if toml_has_section(&contents, section)
                    || !contents.lines().any(|l| {
                        let s = strip_toml_comment(l).trim();
                        s.starts_with('[') && s.ends_with(']')
                    })
                {
                    saw_existing_file = true;
                }
            }
            Ok(None) => {}
            Err(()) => {
                saw_existing_file = true;
            }
        }
    }
    if section == "claude" {
        for path in tsv_candidates {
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
    }
    if saw_existing_file {
        UsageCacheState::Unreadable
    } else {
        UsageCacheState::Missing
    }
}

/// Reads and parses the Claude agent usage cache under `home_dir`, checking `usage.toml` (`[claude]`) before legacy `usage.txt` (`PROG-074`).
pub fn load_usage_cache_from_home(home_dir: &Path) -> UsageCacheState {
    let toml_candidates = [home_dir.join(PRIMARY_USAGE_TOML_CACHE_RELATIVE_PATH)];
    let tsv_candidates = usage_cache_candidate_paths(home_dir);
    load_usage_cache_from_toml_and_tsv(&toml_candidates, &tsv_candidates, "claude")
}

/// Reads and parses the passive `$OWO_HOME/cache/usage.toml` (`[claude]`) or legacy `usage.txt` cache across the 4-step resolver (`$OWO_HOME` -> `~/.owo` -> `~/context` -> legacy).
pub fn load_usage_cache_from_env(
    owo_home_env: Option<&str>,
    home_dir: &Path,
    explicit_override: Option<&Path>,
) -> UsageCacheState {
    if let Some(explicit) = explicit_override {
        return match read_usage_cache_file_hardened(explicit) {
            Ok(Some(contents)) => parse_usage_cache_text(&contents, "claude")
                .map_or(UsageCacheState::Unreadable, UsageCacheState::Available),
            Ok(None) => UsageCacheState::Missing,
            Err(()) => UsageCacheState::Unreadable,
        };
    }
    let toml_candidates = usage_toml_cache_candidate_paths_with_env(owo_home_env, home_dir, None);
    let tsv_candidates = usage_cache_candidate_paths_with_env(owo_home_env, home_dir, None);
    load_usage_cache_from_toml_and_tsv(&toml_candidates, &tsv_candidates, "claude")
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
    /// Cumulative USD session cost for API-billed agents (`$0.42`).
    SessionCost,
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
    /// Trimmed display name of the active Session's Host when available (`"Local"`, `"devbox"`, etc.).
    pub host_label: Option<String>,
    /// Joined compact summary text (`"Local · CPU 34% · RAM 44% · Disk 50%"` or `"CPU -- · RAM -- · Disk --"`).
    pub label: String,
    /// Individual color-coded CPU, RAM, and primary Disk segments rendered inside the clickable control.
    pub metrics: Vec<StatusBarSegment>,
    /// Hover tooltip describing the active Host context, click action (`⌘S`), and Keep Alive state.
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
    /// Optional display label of the active Session's Host rendered in the telemetry box and tooltip.
    pub active_host_label: Option<&'a str>,
    /// Optional latest system metrics snapshot for the active Session's Host (`CPU %`, `RAM %`, `Disk %`).
    pub system_metrics: Option<&'a SystemMetricsSnapshot>,
}

/// Complete pure-Rust view model for one frame of the Bottom Status Bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBarView {
    /// Left-hand ordered telemetry and plan-quota segments joined by ` · `.
    pub segments: Vec<StatusBarSegment>,
    /// Optional active Session folder basename rendered alongside the Daily Audit button in the center group.
    pub folder_name: Option<String>,
    /// Optional clickable breathing Daily Audit button rendered in the center group.
    pub audit_pill: Option<StatusBarAuditPill>,
    /// Optional right-hand clickable System Monitor stats group.
    pub system_pill: Option<StatusBarSystemPill>,
}

impl StatusBarView {
    /// Joins all visible segments, optional folder name, optional audit button, and optional right-hand pill with ` · ` for deterministic testing.
    pub fn plain_text(&self) -> String {
        let mut parts: Vec<String> = self
            .segments
            .iter()
            .map(StatusBarSegment::display_text)
            .collect();
        if let Some(folder) = &self.folder_name {
            parts.push(folder.clone());
        }
        if let Some(audit) = &self.audit_pill {
            parts.push(audit.label.clone());
        }
        if let Some(pill) = &self.system_pill {
            parts.push(pill.label.clone());
        }
        parts.join(STATUS_BAR_SEGMENT_SEPARATOR)
    }
}

/// Projects the active Session's folder basename for the Bottom Status Bar center group.
///
/// Strips trailing `/` separators, preserves root `"/"`, and returns `None` when `show_folder`
/// is disabled or `working_directory` is missing/blank.
pub fn project_status_bar_folder_name(
    working_directory: Option<&str>,
    show_folder: bool,
) -> Option<String> {
    if !show_folder {
        return None;
    }
    let trimmed = working_directory?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed.trim_end_matches('/');
    if stripped.is_empty() {
        return Some("/".to_string());
    }
    let raw_basename = stripped.rsplit('/').next()?;
    let sanitized: String = raw_basename.chars().filter(|ch| !ch.is_control()).collect();
    let basename = sanitized.trim();
    (!basename.is_empty()).then(|| basename.to_string())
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

/// Combines optional `model_label` and `effort_label` into `<Model>·<effort>` without duplicating an existing `·` suffix.
fn format_telemetry_model_and_effort(
    model_label: Option<&str>,
    effort_label: Option<&str>,
) -> Option<String> {
    let model = model_label
        .map(str::trim)
        .filter(|label| !label.is_empty())?;
    let effort = effort_label
        .map(str::trim)
        .filter(|label| !label.is_empty());
    match effort {
        Some(level) if !model.contains('\u{00b7}') => Some(format!("{model}\u{00b7}{level}")),
        _ => Some(model.to_string()),
    }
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
    project_status_bar_for_agent(
        input,
        DetectedAgentKind::GeminiAntigravity,
        agy_context,
        quota_pool_badge,
    )
}

/// Projects `StatusBarInput` tailored cleanly to `agent_kind`, returning `None` when `settings.visible == false`.
///
/// Layouts by agent:
/// - `ClaudeCode`: `Model·effort · ctx % tok · ⚡ sub · 5h · 7d · pace`
/// - `GeminiAntigravity`: `Model·effort · ctx % tok · ⚡ sub · Gem/3P · 5h (or dim 5h off) · 7d · pace`
/// - `Codex`: `Model · ctx % tok · ⚡ sub · 5h · 7d · pace` (omits `plan n/a` when rate limits are absent)
/// - `Grok`: `Model · ctx % tok · ⚡ sub` (omits `ctx --` when unavailable and omits Claude/Codex plan quota badges)
/// - `GeminiCli`: `Model · ctx -- tok · ⚡ sub` (logs report no window; no subscription plan quota)
/// - `OpenCli`: `Model · ctx % tok · ⚡ sub · $cost` (no subscription plan quota)
/// - `Shell`: quiet bar (`CPU · RAM · Disk` pill only, plus `⚡ sub` if explicitly > 0)
pub fn project_status_bar_for_agent(
    input: &StatusBarInput<'_>,
    agent_kind: DetectedAgentKind,
    agy_context: Option<&AgySessionContext>,
    quota_pool_badge: Option<&str>,
) -> Option<StatusBarView> {
    if !input.settings.visible {
        return None;
    }

    let mut segments = Vec::new();
    let is_shell = agent_kind == DetectedAgentKind::Shell;

    if !is_shell
        && input.settings.show_context_window
        && let Some(model_label) = format_telemetry_model_and_effort(
            input.telemetry.model_label.as_deref(),
            input.telemetry.effort_label.as_deref(),
        )
        .or_else(|| {
            agy_context
                .and_then(|ctx| ctx.model_label.as_deref())
                .map(str::trim)
                .filter(|label| !label.is_empty())
                .map(ToString::to_string)
        })
    {
        segments.push(StatusBarSegment {
            kind: StatusBarSegmentKind::Model,
            prefix: String::new(),
            value: model_label,
            suffix: None,
            tone: StatusBarTone::Neutral,
        });
    }

    if !is_shell && input.settings.show_context_window {
        let effective_ctx_pct = input
            .telemetry
            .context_used_percent
            .or_else(|| agy_context.map(|ctx| ctx.context_used_percent));
        match effective_ctx_pct {
            Some(raw_pct) => {
                let pct = raw_pct.min(100);
                let token_suffix = input
                    .telemetry
                    .context_tokens
                    .map(format_compact_tokens)
                    .or_else(|| {
                        agy_context.and_then(|ctx| {
                            let tokens_match = input.telemetry.context_used_percent.is_none()
                                || input.telemetry.context_used_percent
                                    == Some(ctx.context_used_percent.min(100));
                            (tokens_match && !ctx.formatted_tokens.is_empty())
                                .then(|| ctx.formatted_tokens.clone())
                        })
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
                if agent_kind == DetectedAgentKind::Grok {
                    if let Some(tok) = input.telemetry.context_tokens.map(format_compact_tokens) {
                        segments.push(StatusBarSegment {
                            kind: StatusBarSegmentKind::ContextWindow,
                            prefix: "ctx".to_string(),
                            value: tok,
                            suffix: None,
                            tone: StatusBarTone::Neutral,
                        });
                    }
                } else {
                    segments.push(StatusBarSegment {
                        kind: StatusBarSegmentKind::ContextWindow,
                        prefix: "ctx".to_string(),
                        value: "--".to_string(),
                        suffix: input.telemetry.context_tokens.map(format_compact_tokens),
                        tone: StatusBarTone::Dim,
                    });
                }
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

    if agent_kind == DetectedAgentKind::OpenCli
        && let Some(cost_label) = input.telemetry.format_usd()
    {
        segments.push(StatusBarSegment {
            kind: StatusBarSegmentKind::SessionCost,
            prefix: String::new(),
            value: cost_label,
            suffix: None,
            tone: StatusBarTone::Neutral,
        });
    }

    let show_plan_quota = agent_kind.harness_profile().supports_quota_pace;
    if show_plan_quota && input.settings.needs_usage_cache() {
        match input.usage {
            UsageCacheState::Available(usage) => {
                let effective_pool_badge = (agent_kind == DetectedAgentKind::GeminiAntigravity)
                    .then(|| {
                        quota_pool_badge
                            .or(input.telemetry.quota_pool_label.as_deref())
                            .map(str::trim)
                            .filter(|label| !label.is_empty())
                    })
                    .flatten();
                if let Some(badge) = effective_pool_badge {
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
                if agent_kind != DetectedAgentKind::Codex {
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
        let host_label = input
            .active_host_label
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(ToString::to_string);
        let label = host_label
            .iter()
            .cloned()
            .chain(metrics.iter().map(StatusBarSegment::display_text))
            .collect::<Vec<_>>()
            .join(STATUS_BAR_SEGMENT_SEPARATOR);
        let tone = metrics.iter().fold(StatusBarTone::Dim, |acc, seg| {
            max_status_bar_tone(acc, seg.tone)
        });

        let keep_alive_label = if input.keep_alive_enabled {
            "Keep Alive On"
        } else {
            "Keep Alive Off"
        };
        let mut tooltip_parts = Vec::with_capacity(3);
        if let Some(host) = host_label.as_deref() {
            tooltip_parts.push(host);
        }
        tooltip_parts.push("Click to open System Monitor (\u{2318}S)");
        tooltip_parts.push(keep_alive_label);
        let tooltip = tooltip_parts.join(STATUS_BAR_SEGMENT_SEPARATOR);

        StatusBarSystemPill {
            host_label,
            label,
            metrics,
            tooltip,
            tone,
        }
    });

    Some(StatusBarView {
        segments,
        folder_name: None,
        audit_pill: None,
        system_pill,
    })
}

/// Shared POSIX shell fragment emitting `===USAGE===` from `$OWO_HOME`, `~/.owo`, `~/context`
/// (`usage.toml` containing `[claude]` preferred before legacy `usage.txt`), and optionally emitting
/// `===AGY_USAGE===` via `agy usage --json` when the cache is missing, unreadable, or stale (`> USAGE_STALE_THRESHOLD_SECS`) (`RULE-027`).
fn remote_usage_cache_shell_snippet(include_agy_usage_fallback: bool) -> String {
    let toml_has_claude = "grep -Eq '^[[:space:]]*\\[claude\\][[:space:]]*(#.*)?\\r?$'";
    if !include_agy_usage_fallback {
        return format!(
            "echo '{REMOTE_METRICS_SECTION_USAGE}'; \
            if [ -n \"${{OWO_HOME:-}}\" ] && [ -s \"$OWO_HOME/{OWO_HOME_USAGE_TOML_RELATIVE_PATH}\" ] && {toml_has_claude} \"$OWO_HOME/{OWO_HOME_USAGE_TOML_RELATIVE_PATH}\" 2>/dev/null; then \
                cat \"$OWO_HOME/{OWO_HOME_USAGE_TOML_RELATIVE_PATH}\" 2>/dev/null; \
            elif [ -s \"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{OWO_HOME_USAGE_TOML_RELATIVE_PATH}\" ] && {toml_has_claude} \"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{OWO_HOME_USAGE_TOML_RELATIVE_PATH}\" 2>/dev/null; then \
                cat \"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{OWO_HOME_USAGE_TOML_RELATIVE_PATH}\" 2>/dev/null; \
            elif [ -s \"$HOME/{PRIMARY_USAGE_TOML_CACHE_RELATIVE_PATH}\" ] && {toml_has_claude} \"$HOME/{PRIMARY_USAGE_TOML_CACHE_RELATIVE_PATH}\" 2>/dev/null; then \
                cat \"$HOME/{PRIMARY_USAGE_TOML_CACHE_RELATIVE_PATH}\" 2>/dev/null; \
            elif [ -n \"${{OWO_HOME:-}}\" ] && [ -s \"$OWO_HOME/{OWO_HOME_USAGE_RELATIVE_PATH}\" ]; then \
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
        if [ -n \"${{OWO_HOME:-}}\" ] && [ -s \"$OWO_HOME/{OWO_HOME_USAGE_TOML_RELATIVE_PATH}\" ] && {toml_has_claude} \"$OWO_HOME/{OWO_HOME_USAGE_TOML_RELATIVE_PATH}\" 2>/dev/null; then \
            USAGE_FILE=\"$OWO_HOME/{OWO_HOME_USAGE_TOML_RELATIVE_PATH}\"; \
            cat \"$USAGE_FILE\" 2>/dev/null; \
        elif [ -s \"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{OWO_HOME_USAGE_TOML_RELATIVE_PATH}\" ] && {toml_has_claude} \"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{OWO_HOME_USAGE_TOML_RELATIVE_PATH}\" 2>/dev/null; then \
            USAGE_FILE=\"$HOME/{CANONICAL_OWO_HOME_DIR_NAME}/{OWO_HOME_USAGE_TOML_RELATIVE_PATH}\"; \
            cat \"$USAGE_FILE\" 2>/dev/null; \
        elif [ -s \"$HOME/{PRIMARY_USAGE_TOML_CACHE_RELATIVE_PATH}\" ] && {toml_has_claude} \"$HOME/{PRIMARY_USAGE_TOML_CACHE_RELATIVE_PATH}\" 2>/dev/null; then \
            USAGE_FILE=\"$HOME/{PRIMARY_USAGE_TOML_CACHE_RELATIVE_PATH}\"; \
            cat \"$USAGE_FILE\" 2>/dev/null; \
        elif [ -n \"${{OWO_HOME:-}}\" ] && [ -s \"$OWO_HOME/{OWO_HOME_USAGE_RELATIVE_PATH}\" ]; then \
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
            case \"$USAGE_FILE\" in \
                *.toml) U_EPOCH=$(awk '{{gsub(/\\r/, \"\")}} /^[[:space:]]*\\[claude\\][[:space:]]*(#.*)?$/ {{in_c=1; next}} /^[[:space:]]*\\[/ {{in_c=0}} in_c && /^[[:space:]]*epoch_secs[[:space:]]*=/ {{sub(/^[^=]*=[[:space:]]*/, \"\"); sub(/[^0-9].*/, \"\"); if ($0 ~ /^[0-9]+$/) {{print; exit}}}}' \"$USAGE_FILE\" 2>/dev/null) ;; \
                *) USAGE_LINE=$(awk 'NF {{print; exit}}' \"$USAGE_FILE\" 2>/dev/null); U_EPOCH=$(printf '%s' \"$USAGE_LINE\" | awk -F '\\t' 'NF >= 6 && $1 ~ /^[0-9]+$/ && ($2 != \"\" || $4 != \"\") && $6 != \"\" {{print $1; exit}}') ;; \
            esac; \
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

/// Returns `true` when `socket` is a safe single `tmux -L` socket name token (`[A-Za-z0-9._-]`).
fn is_safe_tmux_socket_name(socket: &str) -> bool {
    !socket.is_empty()
        && socket != "."
        && socket != ".."
        && socket
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Builds a remote POSIX shell fragment emitting `===AGY_CONTEXT===` with the latest model-turn
/// token JSON object for `active_cwd`, safely single-quote escaping `active_cwd` as `sys.argv[1]`.
fn remote_agy_context_shell_snippet(active_cwd: &str) -> String {
    remote_agy_context_shell_snippet_with_pane(active_cwd, None, None)
}

/// Builds a remote POSIX shell fragment emitting `===AGY_CONTEXT===`, preferring per-pane
/// `--conversation=<UUID>` argv resolution via `tmux_pane_id` before falling back to
/// symlink-safe `last_conversations.json` with newest-transcript mtime tie-breaking.
fn remote_agy_context_shell_snippet_with_pane(
    active_cwd: &str,
    tmux_pane_id: Option<&str>,
    tmux_socket: Option<&str>,
) -> String {
    let quoted_cwd = shell_single_quote(active_cwd);
    let valid_pane = tmux_pane_id
        .map(str::trim)
        .filter(|pane| validate_pane_id(pane).is_ok())
        .unwrap_or("");
    let valid_socket = tmux_socket
        .map(str::trim)
        .filter(|sock| is_safe_tmux_socket_name(sock))
        .unwrap_or("");
    let quoted_pane = shell_single_quote(valid_pane);
    let quoted_socket = shell_single_quote(valid_socket);
    let python_script = format!(
        r##"import json,os,subprocess,sys
cwd=os.path.expanduser(sys.argv[1]).rstrip("/") or "/"
pane=sys.argv[2] if len(sys.argv)>2 else ""
sock=sys.argv[3] if len(sys.argv)>3 else ""
try: canon_cwd=os.path.realpath(cwd)
except OSError: canon_cwd=cwd
home=os.path.expanduser("~")
hexchars=set("0123456789abcdefABCDEF")
def valid_uuid(v):
    return {AGY_CONVERSATION_UUID_MIN_LEN}<=len(v)<={AGY_CONVERSATION_UUID_MAX_LEN} and all(c in hexchars or c=="-" for c in v) and any(c in hexchars for c in v)
def strip_q(v):
    sq=chr(39); dq=chr(34)
    if len(v)>=2 and ((v[0]==sq and v[-1]==sq) or (v[0]==dq and v[-1]==dq)): return v[1:-1]
    return v
def argv_cid(args):
    toks=args.split(); found=None; i=0
    while i<len(toks):
        t=toks[i]
        if t.startswith("--conversation="):
            cand=strip_q(t[15:])
            if valid_uuid(cand): found=cand
        elif t=="--conversation" and i+1<len(toks):
            cand=strip_q(toks[i+1])
            if valid_uuid(cand): found=cand; i+=1
        i+=1
    return found
cid=None
if pane:
    try:
        cmd=["tmux"]+((["-L",sock]) if sock else [])+["display-message","-p","-t",pane,"#{{pane_pid}}"]
        pid_s=subprocess.check_output(cmd,stderr=subprocess.DEVNULL,timeout=2).decode("utf-8","replace").strip()
        root_pid=int(pid_s)
        ps_out=subprocess.check_output(["ps","-axo","pid=,ppid=,args="],stderr=subprocess.DEVNULL,timeout=2).decode("utf-8","replace")
        children={{}}; args_map={{}}
        for ln in ps_out.splitlines():
            parts=ln.strip().split(None,2)
            if len(parts)<3: continue
            try: p,pp=int(parts[0]),int(parts[1])
            except ValueError: continue
            args_map[p]=parts[2]; children.setdefault(pp,[]).append(p)
        q=[root_pid]; seen=set()
        while q:
            cur=q.pop(0)
            if cur in seen: continue
            seen.add(cur)
            hit=argv_cid(args_map.get(cur,""))
            if hit: cid=hit
            q.extend(children.get(cur,[]))
    except Exception: pass
def transcript_path(c):
    return os.path.join(home,".gemini","antigravity-cli","brain",c,".system_generated","logs","transcript.jsonl")
if not cid:
    idx_path=os.path.join(home,".gemini","antigravity-cli","cache","last_conversations.json")
    try:
        with open(idx_path,"r",encoding="utf-8") as f: data=json.load(f)
    except Exception: data=None
    if isinstance(data,dict):
        cands=[]
        def add_cand(v):
            if isinstance(v,str) and v and "/" not in v and "\\" not in v and ".." not in v and v not in cands: cands.append(v)
        for k in (cwd,canon_cwd): add_cand(data.get(k))
        for k,v in data.items():
            if not isinstance(k,str) or not isinstance(v,str): continue
            nk=k.rstrip("/") or "/"
            if nk==cwd or nk==canon_cwd: add_cand(v)
            else:
                try:
                    if os.path.realpath(k)==canon_cwd: add_cand(v)
                except OSError: pass
        if len(cands)==1: cid=cands[0]
        elif len(cands)>1:
            best=None
            for c in cands:
                try: mt=os.path.getmtime(transcript_path(c))
                except OSError: mt=-1.0
                if best is None or mt>best[0]: best=(mt,c)
            if best is not None: cid=best[1]
if not isinstance(cid,str) or not cid or "/" in cid or "\\" in cid or ".." in cid: sys.exit(0)
tp=transcript_path(cid)
try:
    with open(tp,"rb") as f:
        f.seek(0,2); sz=f.tell()
        win={AGY_TRANSCRIPT_TAIL_BYTES}
        while True:
            f.seek(max(0,sz-win))
            tail=f.read(win).decode("utf-8","replace")
            found=False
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
                    print(json.dumps(out)); found=True; break
            if found or sz<=win or win>={TRANSCRIPT_MAX_TAIL_BYTES}: break
            win=min(win*4,{TRANSCRIPT_MAX_TAIL_BYTES})
except Exception: sys.exit(0)"##
    );
    format!(
        "echo '{REMOTE_METRICS_SECTION_AGY_CONTEXT}'; python3 -c '{python_script}' {quoted_cwd} {quoted_pane} {quoted_socket} 2>/dev/null || true"
    )
}

/// Builds a remote POSIX shell fragment emitting `===CODEX_TELEMETRY===` with strictly numeric
/// `last_token_usage`, `model_context_window`, `rate_limits`, and `model`/`effort` fields from `~/.codex/sessions`.
fn remote_codex_telemetry_shell_snippet(active_cwd: &str) -> String {
    let quoted_cwd = shell_single_quote(active_cwd);
    let python_script = format!(
        r#"import json,os,sys
cwd=os.path.expanduser(sys.argv[1]).rstrip("/") or "/"
try: canon_cwd=os.path.realpath(cwd)
except OSError: canon_cwd=cwd
base=os.path.join(os.path.expanduser("~"),".codex","sessions")
if not os.path.isdir(base): sys.exit(0)
files=[]
for root,dirs,names in os.walk(base):
    rel=os.path.relpath(root,base)
    depth=0 if rel=="." else rel.count(os.sep)+1
    if depth>{CODEX_MAX_WALK_DEPTH}: dirs[:]=[]; continue
    for n in names:
        if n.startswith("rollout-") and n.endswith(".jsonl"):
            p=os.path.join(root,n)
            try: files.append((os.path.getmtime(p),p))
            except OSError: pass
files.sort(reverse=True)
def match_cwd(val):
    if not isinstance(val,str) or not val.strip(): return False
    nv=val.strip().rstrip("/") or "/"
    if nv==cwd or nv==canon_cwd: return True
    try: return os.path.realpath(nv)==canon_cwd
    except OSError: return False
def get_effort(pay):
    ef=pay.get("effort")
    if isinstance(ef,str) and ef.strip(): return ef.strip().lower()
    cm=pay.get("collaboration_mode")
    st=cm.get("settings") if isinstance(cm,dict) else None
    re=st.get("reasoning_effort") if isinstance(st,dict) else None
    if isinstance(re,str) and re.strip(): return re.strip().lower()
    return None
target=None; head_model=None; head_effort=None
for _,p in files[:{CODEX_MAX_RECENT_ROLLOUTS}]:
    try:
        with open(p,"rb") as f: head=f.read({CODEX_HEAD_SCAN_BYTES}).decode("utf-8","replace")
    except OSError: continue
    matched=False; hm=None; he=None
    for ln in head.splitlines():
        s=ln.strip()
        if not s.startswith("{{"): continue
        try: obj=json.loads(s)
        except Exception: continue
        pay=obj.get("payload") if isinstance(obj.get("payload"),dict) else obj
        if isinstance(pay,dict):
            if match_cwd(pay.get("cwd")): matched=True
            if isinstance(pay.get("model"),str) and pay["model"].strip() and hm is None: hm=pay["model"].strip()
            if he is None: he=get_effort(pay)
    if matched:
        target=p; head_model=hm; head_effort=he; break
if not target: sys.exit(0)
try: sz=os.path.getsize(target)
except OSError: sys.exit(0)
win={AGY_TRANSCRIPT_TAIL_BYTES}
while True:
    try:
        with open(target,"rb") as f:
            f.seek(max(0,sz-win))
            tail=f.read().decode("utf-8","replace")
    except OSError: sys.exit(0)
    last_info=None; last_rl=None; model=None; effort=None; compacted=False
    for ln in reversed(tail.splitlines()):
        s=ln.strip()
        if not s.startswith("{{"): continue
        try: obj=json.loads(s)
        except Exception: continue
        t=obj.get("type"); pay=obj.get("payload") if isinstance(obj.get("payload"),dict) else obj
        if not isinstance(pay,dict): continue
        pt=pay.get("type")
        if pt=="context_compacted" or t in ("context_compacted","compacted"):
            if last_info is None: compacted=True
        if t in ("turn_context","session_meta"):
            if model is None and isinstance(pay.get("model"),str) and pay["model"].strip(): model=pay["model"].strip()
            if effort is None: effort=get_effort(pay)
        if pt=="token_count" or t=="token_count":
            info=pay.get("info")
            if last_info is None and not compacted and isinstance(info,dict) and isinstance(info.get("last_token_usage"),dict):
                ltu=info["last_token_usage"]
                clean_ltu={{k:int(ltu[k]) for k in ("input_tokens","cached_input_tokens","output_tokens","total_tokens") if isinstance(ltu.get(k),(int,float)) and not isinstance(ltu.get(k),bool)}}
                if clean_ltu:
                    last_info={{"last_token_usage":clean_ltu}}
                    cw=info.get("model_context_window")
                    if isinstance(cw,(int,float)) and not isinstance(cw,bool): last_info["model_context_window"]=int(cw)
            rl=pay.get("rate_limits")
            if last_rl is None and isinstance(rl,dict):
                clean_rl={{}}
                for wk in ("primary","secondary"):
                    w=rl.get(wk)
                    if isinstance(w,dict) and isinstance(w.get("used_percent"),(int,float)) and not isinstance(w.get("used_percent"),bool):
                        cw={{"used_percent":float(w["used_percent"])}}
                        ra=w.get("resets_at")
                        if isinstance(ra,(int,float)) and not isinstance(ra,bool): cw["resets_at"]=int(ra)
                        elif isinstance(ra,str): cw["resets_at"]=ra
                        clean_rl[wk]=cw
                if clean_rl: last_rl=clean_rl
        if (last_info is not None or compacted) and last_rl is not None and model is not None and effort is not None: break
    if last_info is not None or (compacted and last_rl is not None) or sz<=win or win>={CODEX_ROLLOUT_MAX_TAIL_BYTES}: break
    win=min(win*2,{CODEX_ROLLOUT_MAX_TAIL_BYTES})
if model is None: model=head_model
if effort is None: effort=head_effort
if model or effort:
    meta={{}}
    if model: meta["model"]=model
    if effort: meta["effort"]=effort
    print(json.dumps({{"type":"turn_context","payload":meta}}))
if last_info is not None or last_rl is not None:
    pay={{"type":"token_count"}}
    if last_info is not None: pay["info"]=last_info
    if last_rl is not None: pay["rate_limits"]=last_rl
    print(json.dumps({{"type":"event_msg","payload":pay}}))"#
    );
    format!(
        "echo '{REMOTE_METRICS_SECTION_CODEX_TELEMETRY}'; python3 -c '{python_script}' {quoted_cwd} 2>/dev/null || true"
    )
}

/// Builds a remote POSIX shell fragment emitting `===CLAUDE_CONTEXT===` with strictly numeric
/// last-assistant `message.usage` and `message.model` from `~/.claude/projects/<encoded-cwd>/*.jsonl`,
/// inspecting `tmux_pane_id`'s `ps` tree for a shallowest `--session-id <UUID>` before falling back
/// to the newest `.jsonl` for `active_cwd`.
fn remote_claude_context_shell_snippet_with_pane(
    active_cwd: &str,
    tmux_pane_id: Option<&str>,
    tmux_socket: Option<&str>,
) -> String {
    let quoted_cwd = shell_single_quote(active_cwd);
    let valid_pane = tmux_pane_id
        .map(str::trim)
        .filter(|pane| validate_pane_id(pane).is_ok())
        .unwrap_or("");
    let valid_socket = tmux_socket
        .map(str::trim)
        .filter(|sock| is_safe_tmux_socket_name(sock))
        .unwrap_or("");
    let quoted_pane = shell_single_quote(valid_pane);
    let quoted_socket = shell_single_quote(valid_socket);
    let python_script = format!(
        r##"import json,os,subprocess,sys
cwd=os.path.expanduser(sys.argv[1]).rstrip("/") or "/"
pane=sys.argv[2] if len(sys.argv)>2 else ""
sock=sys.argv[3] if len(sys.argv)>3 else ""
try: canon_cwd=os.path.realpath(cwd)
except OSError: canon_cwd=cwd
base=os.path.join(os.path.expanduser("~"),".claude","projects")
if not os.path.isdir(base): sys.exit(0)
hexchars=set("0123456789abcdefABCDEF")
def valid_uuid(v):
    return {AGY_CONVERSATION_UUID_MIN_LEN}<=len(v)<={AGY_CONVERSATION_UUID_MAX_LEN} and all(c in hexchars or c=="-" for c in v) and any(c in hexchars for c in v)
def strip_q(v):
    sq=chr(39); dq=chr(34)
    if len(v)>=2 and ((v[0]==sq and v[-1]==sq) or (v[0]==dq and v[-1]==dq)): return v[1:-1]
    return v
def argv_sid(args):
    toks=args.split(); i=0
    while i<len(toks):
        t=toks[i]
        if t.startswith("--session-id="):
            cand=strip_q(t[13:])
            if valid_uuid(cand): return cand
        elif t=="--session-id" and i+1<len(toks):
            cand=strip_q(toks[i+1])
            if valid_uuid(cand): return cand
        i+=1
    return None
sid=None
if pane:
    try:
        cmd=["tmux"]+((["-L",sock]) if sock else [])+["display-message","-p","-t",pane,"#{{pane_pid}}"]
        pid_s=subprocess.check_output(cmd,stderr=subprocess.DEVNULL,timeout=2).decode("utf-8","replace").strip()
        root_pid=int(pid_s)
        ps_out=subprocess.check_output(["ps","-axo","pid=,ppid=,args="],stderr=subprocess.DEVNULL,timeout=2).decode("utf-8","replace")
        children={{}}; args_map={{}}
        for ln in ps_out.splitlines():
            parts=ln.strip().split(None,2)
            if len(parts)<3: continue
            try: p,pp=int(parts[0]),int(parts[1])
            except ValueError: continue
            args_map[p]=parts[2]; children.setdefault(pp,[]).append(p)
        q=[root_pid]; seen=set()
        while q and sid is None:
            cur=q.pop(0)
            if cur in seen: continue
            seen.add(cur)
            hit=argv_sid(args_map.get(cur,""))
            if hit: sid=hit; break
            q.extend(children.get(cur,[]))
    except Exception: pass
def enc_all(p): return "".join(c if (c.isalnum() or c=="-") else "-" for c in p)
def enc_slash(p): return p.replace("/","-")
cand_dirs=[]
for p in (cwd,canon_cwd):
    for d in (enc_all(p),enc_slash(p)):
        full=os.path.join(base,d)
        if os.path.isdir(full) and full not in cand_dirs: cand_dirs.append(full)
target_files=[]
if sid:
    for d in cand_dirs:
        fp=os.path.join(d,sid+".jsonl")
        if os.path.isfile(fp): target_files.append(fp)
else:
    files=[]
    for d in cand_dirs:
        try:
            for n in os.listdir(d):
                if n.endswith(".jsonl"):
                    fp=os.path.join(d,n)
                    try: files.append((os.path.getmtime(fp),fp))
                    except OSError: pass
        except OSError: pass
    files.sort(reverse=True)
    target_files=[fp for _,fp in files[:4]]
for fp in target_files:
    try:
        with open(fp,"rb") as f:
            f.seek(0,2); sz=f.tell()
            win={AGY_TRANSCRIPT_TAIL_BYTES}
            while True:
                f.seek(max(0,sz-win))
                tail=f.read(win).decode("utf-8","replace")
                for ln in reversed(tail.splitlines()):
                    s=ln.strip()
                    if not s.startswith("{{"): continue
                    try: obj=json.loads(s)
                    except Exception: continue
                    if obj.get("isSidechain") is True: continue
                    if obj.get("type") not in (None,"assistant"): continue
                    msg=obj.get("message")
                    if not isinstance(msg,dict): continue
                    m=msg.get("model")
                    if isinstance(m,str) and m.strip()=="<synthetic>": continue
                    u=msg.get("usage")
                    if not isinstance(u,dict): continue
                    cu={{k:int(u[k]) for k in ("input_tokens","cache_creation_input_tokens","cache_read_input_tokens") if isinstance(u.get(k),(int,float)) and not isinstance(u.get(k),bool)}}
                    if not cu: continue
                    out_msg={{"usage":cu}}
                    if isinstance(m,str): out_msg["model"]=m
                    print(json.dumps({{"type":"assistant","message":out_msg}})); sys.exit(0)
                if sz<=win or win>={TRANSCRIPT_MAX_TAIL_BYTES}: break
                win=min(win*4,{TRANSCRIPT_MAX_TAIL_BYTES})
    except OSError: continue"##
    );
    format!(
        "echo '{REMOTE_METRICS_SECTION_CLAUDE_CONTEXT}'; python3 -c '{python_script}' {quoted_cwd} {quoted_pane} {quoted_socket} 2>/dev/null || true"
    )
}

/// Builds a remote POSIX shell fragment emitting `===GEMINI_CONTEXT===` with strictly numeric
/// last-turn `tokens.input` and `model` from `~/.gemini/tmp/*/chats/*.json`.
fn remote_gemini_cli_context_shell_snippet(active_cwd: &str) -> String {
    let quoted_cwd = shell_single_quote(active_cwd);
    let python_script = format!(
        r#"import hashlib,json,os,sys
cwd=os.path.expanduser(sys.argv[1]).rstrip("/") or "/"
try: canon_cwd=os.path.realpath(cwd)
except OSError: canon_cwd=cwd
base=os.path.join(os.path.expanduser("~"),".gemini","tmp")
if not os.path.isdir(base): sys.exit(0)
hashes={{hashlib.sha256(p.encode("utf-8")).hexdigest() for p in (cwd,canon_cwd)}}
chat_dirs=[]
try: entries=os.listdir(base)
except OSError: entries=[]
for name in entries:
    d=os.path.join(base,name)
    cd=os.path.join(d,"chats")
    if not os.path.isdir(cd): continue
    matched=name in hashes
    if not matched:
        pr=os.path.join(d,".project_root")
        try:
            with open(pr,"r",encoding="utf-8") as f: root_p=f.read().strip().rstrip("/") or "/"
            matched=(root_p==cwd or root_p==canon_cwd)
            if not matched:
                try: matched=os.path.realpath(root_p)==canon_cwd
                except OSError: pass
        except OSError: pass
    if matched: chat_dirs.append(cd)
files=[]
for cd in chat_dirs:
    try:
        for n in os.listdir(cd):
            if n.endswith(".json"):
                fp=os.path.join(cd,n)
                try:
                    st=os.stat(fp)
                    if st.st_size<={MAX_GEMINI_CHAT_FILE_BYTES}: files.append((st.st_mtime,fp))
                except OSError: pass
    except OSError: pass
files.sort(reverse=True)
for _,fp in files[:4]:
    try:
        with open(fp,"r",encoding="utf-8") as f: data=json.load(f)
    except Exception: continue
    if not isinstance(data,dict): continue
    msgs=data.get("messages")
    if not isinstance(msgs,list): continue
    rm=data.get("model") if isinstance(data.get("model"),str) else None
    for msg in reversed(msgs):
        if not isinstance(msg,dict): continue
        toks=msg.get("tokens"); um=msg.get("usageMetadata") or msg.get("usage_metadata")
        inp=None
        if isinstance(toks,dict) and isinstance(toks.get("input"),(int,float)) and not isinstance(toks.get("input"),bool):
            inp=int(toks["input"])
        elif isinstance(um,dict) and isinstance(um.get("promptTokenCount"),(int,float)) and not isinstance(um.get("promptTokenCount"),bool):
            inp=int(um["promptTokenCount"])
        elif isinstance(msg.get("promptTokenCount"),(int,float)) and not isinstance(msg.get("promptTokenCount"),bool):
            inp=int(msg["promptTokenCount"])
        if inp is not None:
            m=msg.get("model") if isinstance(msg.get("model"),str) else rm
            entry={{"tokens":{{"input":inp}}}}
            if m: entry["model"]=m
            print(json.dumps({{"messages":[entry]}})); sys.exit(0)"#
    );
    format!(
        "echo '{REMOTE_METRICS_SECTION_GEMINI_CONTEXT}'; python3 -c '{python_script}' {quoted_cwd} 2>/dev/null || true"
    )
}

/// Builds a remote POSIX shell fragment emitting `===GROK_CONTEXT===` with strictly numeric
/// last-turn `turn_completed` usage and `model` from `$GROK_HOME/sessions/<url-encoded-cwd>/<uuid>/`.
fn remote_grok_context_shell_snippet(active_cwd: &str) -> String {
    let quoted_cwd = shell_single_quote(active_cwd);
    let python_script = format!(
        r#"import json,math,os,sys,urllib.parse
cwd=os.path.expanduser(sys.argv[1]).rstrip("/") or "/"
try: canon_cwd=os.path.realpath(cwd)
except OSError: canon_cwd=cwd
gh=os.environ.get("GROK_HOME","").strip()
base=os.path.join(os.path.expanduser(gh) if gh else os.path.join(os.path.expanduser("~"),".grok"),"sessions")
if not os.path.isdir(base): sys.exit(0)
ws_dirs=[]
try: entries=os.listdir(base)
except OSError: entries=[]
for name in entries:
    d=os.path.join(base,name)
    if not os.path.isdir(d): continue
    dec=urllib.parse.unquote(name).rstrip("/") or "/"
    matched=(dec==cwd or dec==canon_cwd)
    if not matched:
        try: matched=os.path.realpath(dec)==canon_cwd
        except OSError: pass
    if matched: ws_dirs.append(d)
sessions=[]
for wd in ws_dirs:
    try:
        for sid in os.listdir(wd):
            sd=os.path.join(wd,sid)
            if not os.path.isdir(sd): continue
            up=os.path.join(sd,"updates.jsonl")
            sp=os.path.join(sd,"summary.json")
            mt=0.0
            for p in (up,sp):
                try: mt=max(mt,os.stat(p).st_mtime)
                except OSError: pass
            if mt>0.0: sessions.append((mt,sd,sp,up))
    except OSError: pass
sessions.sort(reverse=True)
for _,sd,sp,up in sessions[:4]:
    summary_model=None
    try:
        with open(sp,"rb") as f: raw_s=f.read({MAX_GROK_SUMMARY_FILE_BYTES}+1)
        if len(raw_s)<={MAX_GROK_SUMMARY_FILE_BYTES}:
            sm=json.loads(raw_s.decode("utf-8","ignore"))
            if isinstance(sm,dict):
                for k in ("current_model_id","model_id","model"):
                    v=sm.get(k)
                    if isinstance(v,str) and v.strip():
                        summary_model=v.strip(); break
    except Exception: pass
    turn_obj=None
    try:
        with open(up,"rb") as f:
            f.seek(0,os.SEEK_END)
            sz=f.tell()
            f.seek(max(0,sz-{AGY_TRANSCRIPT_TAIL_BYTES}))
            tail=f.read().decode("utf-8","ignore")
        for line in reversed(tail.splitlines()):
            line=line.strip()
            if not line.startswith("{{"): continue
            try: obj=json.loads(line)
            except Exception: continue
            if not isinstance(obj,dict): continue
            cand=obj
            if isinstance(obj.get("params"),dict) and isinstance(obj["params"].get("update"),dict):
                cand=obj["params"]["update"]
            elif isinstance(obj.get("update"),dict):
                cand=obj["update"]
            if cand.get("sessionUpdate")!="turn_completed" and cand.get("type")!="turn_completed": continue
            u=cand.get("usage")
            if not isinstance(u,dict): continue
            out_u={{}}
            for k in ("promptTokens","completionTokens","totalTokens","cacheReadTokens","cacheWriteTokens","prompt_tokens","completion_tokens","total_tokens","cache_read_tokens","cache_write_tokens"):
                v=u.get(k)
                if isinstance(v,(int,float)) and not isinstance(v,bool) and math.isfinite(v) and v>=0: out_u[k]=int(v)
            pt=out_u.get("promptTokens",out_u.get("prompt_tokens",0))
            cr=out_u.get("cacheReadTokens",out_u.get("cache_read_tokens",0))
            cw=out_u.get("cacheWriteTokens",out_u.get("cache_write_tokens",0))
            has_tot=("totalTokens" in out_u) or ("total_tokens" in out_u)
            if not (pt>0 or cr>0 or cw>0 or has_tot): continue
            tm=cand.get("model") if isinstance(cand.get("model"),str) and cand.get("model").strip() else None
            turn_obj={{"sessionUpdate":"turn_completed","usage":out_u}}
            if tm: turn_obj["model"]=tm.strip()
            break
    except Exception: pass
    if turn_obj is not None:
        out={{"turn":turn_obj}}
        if summary_model: out["current_model_id"]=summary_model
        print(json.dumps(out)); sys.exit(0)"#
    );
    format!(
        "echo '{REMOTE_METRICS_SECTION_GROK_CONTEXT}'; python3 -c '{python_script}' {quoted_cwd} 2>/dev/null || true"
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

/// Builds an agent-aware remote POSIX shell probe fetching provider-isolated quota and per-pane /
/// per-agent structured numeric telemetry in a single SSH round trip (`RULE-027`).
pub fn build_remote_usage_cache_script_for_agent(
    agent: DetectedAgentKind,
    active_cwd: Option<&str>,
    tmux_pane_id: Option<&str>,
    tmux_socket: Option<&str>,
    include_usage: bool,
    include_agy_usage: bool,
) -> String {
    let mut script = format!("echo '{REMOTE_METRICS_SECTION_EPOCH}'; date +%s 2>/dev/null");
    let clean_cwd = active_cwd.map(str::trim).filter(|dir| !dir.is_empty());
    match agent {
        DetectedAgentKind::ClaudeCode => {
            if include_usage {
                script.push_str("; ");
                script.push_str(&remote_usage_cache_shell_snippet(false));
            }
            if let Some(cwd) = clean_cwd {
                script.push_str("; ");
                script.push_str(&remote_claude_context_shell_snippet_with_pane(
                    cwd,
                    tmux_pane_id,
                    tmux_socket,
                ));
            }
        }
        DetectedAgentKind::GeminiAntigravity => {
            if include_usage && include_agy_usage {
                script.push_str("; ");
                script.push_str(&remote_agy_usage_unconditional_shell_snippet());
            }
            if let Some(cwd) = clean_cwd {
                script.push_str("; ");
                script.push_str(&remote_agy_context_shell_snippet_with_pane(
                    cwd,
                    tmux_pane_id,
                    tmux_socket,
                ));
            }
        }
        DetectedAgentKind::Codex => {
            if let Some(cwd) = clean_cwd {
                script.push_str("; ");
                script.push_str(&remote_codex_telemetry_shell_snippet(cwd));
            }
        }
        DetectedAgentKind::GeminiCli => {
            if let Some(cwd) = clean_cwd {
                script.push_str("; ");
                script.push_str(&remote_gemini_cli_context_shell_snippet(cwd));
            }
        }
        DetectedAgentKind::Grok => {
            if let Some(cwd) = clean_cwd {
                script.push_str("; ");
                script.push_str(&remote_grok_context_shell_snippet(cwd));
            }
        }
        DetectedAgentKind::Kimi | DetectedAgentKind::OpenCli | DetectedAgentKind::Shell => {}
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
    } else if let Some(parsed) = parse_usage_cache_text(usage_raw, "claude") {
        UsageCacheState::Available(parsed)
    } else if !toml_has_section(usage_raw, "claude")
        && usage_raw.lines().any(|line| {
            let s = strip_toml_comment(line).trim();
            s.starts_with('[') && s.ends_with(']')
        })
    {
        UsageCacheState::Missing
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
    /// Parsed Codex CLI `rollout-*.jsonl` context and rate limits from `===CODEX_TELEMETRY===`, when available.
    pub codex_telemetry: Option<CodexSessionTelemetry>,
    /// Parsed Claude Code JSONL fallback context from `===CLAUDE_CONTEXT===`, when available.
    pub claude_context: Option<AgentContextSnapshot>,
    /// Parsed Gemini CLI chat JSON fallback context from `===GEMINI_CONTEXT===`, when available.
    pub gemini_context: Option<AgentContextSnapshot>,
    /// Parsed Grok Build session transcript fallback context from `===GROK_CONTEXT===`, when available.
    pub grok_context: Option<AgentContextSnapshot>,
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
    let codex_telemetry = sections
        .get(REMOTE_METRICS_SECTION_CODEX_TELEMETRY)
        .and_then(|body| parse_codex_rollout_tail(body));
    let claude_context = sections
        .get(REMOTE_METRICS_SECTION_CLAUDE_CONTEXT)
        .and_then(|body| parse_claude_transcript_tail(body));
    let gemini_context = sections
        .get(REMOTE_METRICS_SECTION_GEMINI_CONTEXT)
        .and_then(|body| parse_gemini_cli_chat_usage(body));
    let grok_context = sections
        .get(REMOTE_METRICS_SECTION_GROK_CONTEXT)
        .and_then(|body| parse_grok_remote_context(body));
    RemoteUsageProbeResult {
        usage_cache,
        epoch_secs,
        agy_usage_attempted,
        agy_usage,
        agy_quota,
        agy_context,
        codex_telemetry,
        claude_context,
        gemini_context,
        grok_context,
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
            REMOTE_METRICS_SECTION_CODEX_TELEMETRY => Some(REMOTE_METRICS_SECTION_CODEX_TELEMETRY),
            REMOTE_METRICS_SECTION_CLAUDE_CONTEXT => Some(REMOTE_METRICS_SECTION_CLAUDE_CONTEXT),
            REMOTE_METRICS_SECTION_GEMINI_CONTEXT => Some(REMOTE_METRICS_SECTION_GEMINI_CONTEXT),
            REMOTE_METRICS_SECTION_GROK_CONTEXT => Some(REMOTE_METRICS_SECTION_GROK_CONTEXT),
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

impl AgySessionContext {
    /// Projects this `agy` transcript snapshot into a unified `AgentContextSnapshot`.
    pub fn to_agent_context_snapshot(&self) -> AgentContextSnapshot {
        let context_window = if self.context_used_percent > 0 {
            let inferred = ((self.context_tokens as f64) * 100.0
                / f64::from(self.context_used_percent))
            .round() as u64;
            if inferred <= 300_000 {
                AGY_CONTEXT_WINDOW_CLAUDE_200K
            } else {
                AGY_CONTEXT_WINDOW_DEFAULT
            }
        } else {
            AGY_CONTEXT_WINDOW_DEFAULT
        };
        AgentContextSnapshot {
            context_used_percent: self.context_used_percent,
            context_tokens: self.context_tokens,
            context_window,
            formatted_tokens: self.formatted_tokens.clone(),
            model_label: self.model_label.clone(),
            effort_label: None,
            raw_model: self.model_label.clone(),
            agent_session_id: None,
        }
    }
}

/// Structured read-only context occupancy and model metadata parsed from an agent's local store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentContextSnapshot {
    /// Rounded percentage of the model's context window currently filled (`0..=100`; meaningless when `context_window` is `0`, see `context_percent`).
    pub context_used_percent: u8,
    /// Prompt/context tokens currently occupied on the latest turn.
    pub context_tokens: u64,
    /// Model context window capacity in tokens used to compute `context_used_percent` (`0` when unknown).
    pub context_window: u64,
    /// Compact human-readable token count (`999`, `82k`, `268k`, `1.2M`).
    pub formatted_tokens: String,
    /// Optional formatted model display label (for example `"Claude Opus 4.6"`, `"Gemini 2.5 Pro"`).
    pub model_label: Option<String>,
    /// Optional reasoning/effort tier label when reported separately (for example `"high"`).
    pub effort_label: Option<String>,
    /// Optional raw unformatted model identifier for pool classification (for example `"claude-opus-4-6"`).
    pub raw_model: Option<String>,
    /// Coding agent's own session or conversation ID discovered alongside this context snapshot, when known.
    pub agent_session_id: Option<String>,
}

impl AgentContextSnapshot {
    /// Context fill percentage, or `None` when the agent's logs did not report a window.
    pub fn context_percent(&self) -> Option<u8> {
        (self.context_window > 0).then_some(self.context_used_percent.min(100))
    }

    /// Converts this structured store snapshot into a Tier-2 `SessionTelemetry` for per-field merging.
    pub fn to_session_telemetry(&self) -> SessionTelemetry {
        SessionTelemetry {
            context_used_percent: self.context_percent(),
            active_subagents: None,
            model_label: self.model_label.clone(),
            effort_label: self.effort_label.clone(),
            context_tokens: Some(self.context_tokens),
            context_window: (self.context_window > 0).then_some(self.context_window),
            session_cost_microdollars: None,
            quota_pool_label: None,
        }
    }
}

/// Maximum percentage-point delta tolerated between Tier-1 `context_used_percent` and Tier-2
/// `AgentContextSnapshot::context_percent()` before suppressing `context_tokens` as stale.
/// Allows minor baseline-token rounding differences (e.g., Codex `BASELINE_TOKENS = 12_000`).
const STRUCTURED_CONTEXT_PERCENT_TOLERANCE: u8 = 5;

/// Merges Tier-1 (`primary` OSC/statusline) telemetry with an optional Tier-2 structured store
/// `AgentContextSnapshot` field by field (`RULE-027`).
///
/// Tier-1 fields always win when present; Tier-2 fills any missing `model_label`, `effort_label`,
/// `context_used_percent`, `context_window`, or `context_tokens` (suppressing `context_tokens` only
/// when Tier-2 also reports a `context_percent()` that materially disagrees with Tier-1 beyond
/// `STRUCTURED_CONTEXT_PERCENT_TOLERANCE`).
pub fn merge_session_telemetry_with_structured(
    primary: SessionTelemetry,
    structured: Option<&AgentContextSnapshot>,
) -> SessionTelemetry {
    let Some(snapshot) = structured else {
        return primary;
    };
    let mut fallback = snapshot.to_session_telemetry();
    let suppress_tokens = match (primary.context_used_percent, snapshot.context_percent()) {
        (Some(primary_pct), Some(snap_pct)) => {
            snap_pct.abs_diff(primary_pct.min(100)) > STRUCTURED_CONTEXT_PERCENT_TOLERANCE
        }
        (Some(_), None) => snapshot.context_tokens == 0,
        (None, _) => false,
    };
    if suppress_tokens {
        fallback.context_tokens = None;
    }
    merge_session_telemetry(primary, fallback)
}

/// One rolling rate-limit window parsed from a Codex CLI `rollout-*.jsonl` `token_count` event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CodexRateLimitWindow {
    /// Clamped percentage of this quota window used (`0.0..=100.0`).
    pub used_percent: f32,
    /// Optional UTC Unix epoch timestamp in seconds when this window resets.
    pub resets_at_epoch_secs: Option<i64>,
}

/// Structured context occupancy, model metadata, and rolling quota windows parsed from Codex CLI `rollout-*.jsonl`.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexSessionTelemetry {
    /// Latest turn context occupancy and model metadata, when a `token_count` `last_token_usage` event exists.
    pub context: Option<AgentContextSnapshot>,
    /// Five-hour primary rolling quota window (`rate_limits.primary`), when present.
    pub primary_rate_limit: Option<CodexRateLimitWindow>,
    /// Seven-day secondary rolling quota window (`rate_limits.secondary`), when present.
    pub secondary_rate_limit: Option<CodexRateLimitWindow>,
    /// Optional raw model identifier from `turn_context` / `session_meta`.
    pub model: Option<String>,
}

impl CodexSessionTelemetry {
    /// Projects Codex `rate_limits.primary` (5h) and `rate_limits.secondary` (7d) into `AgentUsageMetrics`
    /// relative to `now_epoch_secs`, returning `None` when no rate-limit windows were reported (e.g. API key mode).
    pub fn to_usage_metrics(&self, now_epoch_secs: i64) -> Option<AgentUsageMetrics> {
        if self.primary_rate_limit.is_none() && self.secondary_rate_limit.is_none() {
            return None;
        }
        let (five_hour_percent, five_hour_reset, five_hour_disabled) = match self.primary_rate_limit
        {
            Some(window) => (
                window.used_percent.clamp(0.0, 100.0),
                format_reset_countdown(window.resets_at_epoch_secs, now_epoch_secs),
                false,
            ),
            None => (0.0, String::new(), true),
        };
        let (seven_day_percent, seven_day_reset, seven_day_reset_epoch) =
            match self.secondary_rate_limit {
                Some(window) => (
                    window.used_percent.clamp(0.0, 100.0),
                    format_reset_countdown(window.resets_at_epoch_secs, now_epoch_secs),
                    window.resets_at_epoch_secs,
                ),
                None => (0.0, String::new(), None),
            };
        let pace_percent = compute_weekly_pace_percent(
            f64::from(seven_day_percent),
            seven_day_reset_epoch,
            now_epoch_secs,
        );
        Some(AgentUsageMetrics {
            epoch_secs: now_epoch_secs,
            five_hour_percent,
            five_hour_reset,
            seven_day_percent,
            seven_day_reset,
            pace_percent,
            five_hour_disabled,
            five_hour_unavailable: false,
        })
    }
}

/// Computes signed 7-day burn pace delta relative to an even weekly burn curve (`RULE-027`).
fn compute_weekly_pace_percent(
    seven_day_used: f64,
    seven_day_reset_epoch: Option<i64>,
    now_epoch_secs: i64,
) -> i32 {
    match seven_day_reset_epoch.filter(|&ts| ts > AGY_USAGE_EPOCH_MIN_VALID_SECS) {
        Some(reset_7d_epoch) => {
            let remaining_secs = reset_7d_epoch.saturating_sub(now_epoch_secs);
            let elapsed_secs = SECS_PER_WEEK
                .saturating_sub(remaining_secs)
                .clamp(0, SECS_PER_WEEK);
            let expected_used = (elapsed_secs as f64 / SECS_PER_WEEK as f64) * 100.0;
            (expected_used - seven_day_used).round() as i32
        }
        None => 0,
    }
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
pub fn parse_agy_usage_pools_json(raw_json: &str, now_epoch_secs: i64) -> Option<AgyQuotaSnapshot> {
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
        let pace_percent =
            compute_weekly_pace_percent(seven_day_used, seven_day_reset_epoch, now_epoch_secs);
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
                five_hour_unavailable: false,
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

/// Returns the model context window size in tokens for a Claude Code transcript `model` identifier
/// when no runtime `context_window_size` is provided (`#484`).
///
/// `[1m]` and Claude Opus/Sonnet 4.6+ / 5+ default to `1_000_000`; earlier `claude-*` models
/// (3.x, 4.0, 4.5, Haiku) default to `200_000`; missing or unrecognized non-Claude models return `0`.
pub fn claude_context_window_for_model(model: Option<&str>) -> u64 {
    let Some(raw) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return 0;
    };
    let lower = raw.to_ascii_lowercase();
    if lower.contains("[1m]") {
        return AGY_CONTEXT_WINDOW_CLAUDE_1M;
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
    0
}

/// Returns the model context window size in tokens for an `agy` transcript `model` identifier.
pub fn agy_context_window_for_model(model: Option<&str>) -> u64 {
    let Some(raw) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return AGY_CONTEXT_WINDOW_DEFAULT;
    };
    if raw.to_ascii_lowercase().starts_with("gemini-") {
        return AGY_CONTEXT_WINDOW_DEFAULT;
    }
    let claude_window = claude_context_window_for_model(Some(raw));
    if claude_window > 0 {
        claude_window
    } else {
        AGY_CONTEXT_WINDOW_DEFAULT
    }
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

/// Strips optional `[1m]` context tags and trailing 8-digit release date tokens (`20250929`)
/// before formatting a raw model identifier into `(base_label, optional_effort)`.
fn split_agent_model_label_and_effort(raw_model: &str) -> Option<(String, Option<String>)> {
    let trimmed = raw_model.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_tag = trimmed.split('[').next().map(str::trim).unwrap_or(trimmed);
    let mut parts: Vec<&str> = without_tag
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
    if parts.len() >= 2
        && let Some(&last) = parts.last()
        && last.len() == 8
        && last.starts_with("20")
        && last.bytes().all(|b| b.is_ascii_digit())
    {
        parts.pop();
    }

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
    Some((base, effort))
}

/// Formats an `agy` transcript model identifier into a compact Status Bar label
/// (for example `"gemini-4-neon-high"` -> `"Gemini 4 Neon·high"`, `"claude-opus-5-5-high"` -> `"Claude Opus 5.5·high"`).
pub fn format_agy_model_label(raw_model: &str) -> Option<String> {
    let (base, effort) = split_agent_model_label_and_effort(raw_model)?;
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

/// Returns `true` when `raw` is a strictly valid hex-dash `agy` conversation UUID (`[0-9a-fA-F-]`, length `8..=64`, zero traversal).
fn is_valid_agy_conversation_uuid(raw: &str) -> bool {
    let len = raw.len();
    (AGY_CONVERSATION_UUID_MIN_LEN..=AGY_CONVERSATION_UUID_MAX_LEN).contains(&len)
        && raw.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        && raw.bytes().any(|b| b.is_ascii_hexdigit())
}

/// Strips one matching pair of surrounding single or double ASCII quotes from an argv token.
fn strip_matching_quotes(token: &str) -> &str {
    let bytes = token.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        &token[1..token.len() - 1]
    } else {
        token
    }
}

/// Extracts a validated `--conversation=<UUID>` or `--conversation <UUID>` identifier from a process argv string.
///
/// Rejects path traversal, slashes, invalid characters, and short `-c` flags to avoid false positives.
pub fn extract_agy_conversation_id_from_argv(argv: &str) -> Option<String> {
    extract_uuid_flag_from_argv(argv, "--conversation")
}

/// Extracts a validated hex-dash `<flag>=<UUID>` or `<flag> <UUID>` value from a process argv string (last wins).
fn extract_uuid_flag_from_argv(argv: &str, flag: &str) -> Option<String> {
    let tokens: Vec<&str> = argv.split_whitespace().collect();
    let flag_with_value = format!("{flag}=");
    let mut found: Option<String> = None;
    let mut idx = 0usize;
    while idx < tokens.len() {
        let token = tokens[idx];
        if let Some(raw_value) = token.strip_prefix(flag_with_value.as_str()) {
            let candidate = strip_matching_quotes(raw_value);
            if is_valid_agy_conversation_uuid(candidate) {
                found = Some(candidate.to_string());
            }
        } else if token == flag
            && let Some(&next) = tokens.get(idx + 1)
        {
            let candidate = strip_matching_quotes(next);
            if is_valid_agy_conversation_uuid(candidate) {
                found = Some(candidate.to_string());
                idx += 1;
            }
        }
        idx += 1;
    }
    found
}

/// Extracts a validated `--conversation=<UUID>` from `root_pid` or any descendant process inside
/// `ps -axo pid=,ppid=,args=` output, isolating parallel `agy` panes sharing one repository (`PROG-038`).
pub fn extract_agy_conversation_id_from_ps_tree(ps_output: &str, root_pid: u32) -> Option<String> {
    extract_from_ps_tree(ps_output, root_pid, extract_agy_conversation_id_from_argv).pop()
}

/// Extracts a validated `--session-id <UUID>` from `root_pid` or any descendant process inside
/// `ps -axo pid=,ppid=,args=` output, binding each Claude Code pane to its own transcript. The shallowest match
/// wins, so a nested `claude -p --session-id …` run from the pane's own Bash tool never steals the binding.
pub fn extract_claude_session_id_from_ps_tree(ps_output: &str, root_pid: u32) -> Option<String> {
    extract_from_ps_tree(ps_output, root_pid, |argv| {
        extract_uuid_flag_from_argv(argv, "--session-id")
    })
    .into_iter()
    .next()
}

/// Returns `true` when `token` names the Codex CLI executable (`codex` or `codex-cli`, with optional path).
fn is_codex_executable_token(token: &str) -> bool {
    let base = strip_matching_quotes(token)
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(token)
        .trim_start_matches('-');
    base.eq_ignore_ascii_case("codex") || base.eq_ignore_ascii_case("codex-cli")
}

/// Extracts a validated session UUID from a `codex resume <UUID>` command line, rejecting flags,
/// non-Codex commands, and `"resume"` occurring inside a prompt argument or another subcommand.
fn extract_codex_session_id_from_argv(argv: &str) -> Option<String> {
    let tokens: Vec<&str> = argv.split_whitespace().collect();
    let codex_pos = tokens.iter().position(|tok| is_codex_executable_token(tok))?;
    for &prefix in &tokens[..codex_pos] {
        let base = strip_matching_quotes(prefix)
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(prefix);
        if !matches!(base, "env" | "node" | "npx" | "bun" | "deno") && !prefix.contains('=') {
            return None;
        }
    }
    let mut idx = codex_pos + 1;
    while idx < tokens.len() {
        let tok = tokens[idx];
        if tok == "resume" {
            for &arg in &tokens[idx + 1..] {
                if arg.starts_with('-') {
                    continue;
                }
                let candidate = strip_matching_quotes(arg);
                if is_valid_agy_conversation_uuid(candidate) {
                    return Some(candidate.to_string());
                }
            }
            return None;
        }
        if matches!(
            tok,
            "-m" | "--model"
                | "-c"
                | "--config"
                | "-C"
                | "--cd"
                | "-p"
                | "--profile"
                | "-s"
                | "--sandbox"
                | "-a"
                | "--ask-for-approval"
        ) {
            idx += 2;
        } else if tok.starts_with('-') {
            idx += 1;
        } else {
            return None;
        }
    }
    None
}

/// Extracts a validated `codex resume <UUID>` session id from `root_pid` or its descendants in
/// `ps -axo pid=,ppid=,args=` output (shallowest match wins).
pub fn extract_codex_session_id_from_ps_tree(ps_output: &str, root_pid: u32) -> Option<String> {
    extract_from_ps_tree(ps_output, root_pid, extract_codex_session_id_from_argv)
        .into_iter()
        .next()
}

/// Returns `true` when a process argv represents Codex or a JS/runtime wrapper that may host Codex.
fn is_codex_or_runtime_argv(argv: &str) -> bool {
    argv.split_whitespace().take(4).any(|tok| {
        is_codex_executable_token(tok)
            || matches!(
                strip_matching_quotes(tok)
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(tok),
                "node" | "bun" | "deno"
            )
    })
}

/// Collects PIDs of Codex (or JS runtime wrapper) processes under `root_pid` in `ps -axo pid=,ppid=,args=`
/// output breadth-first, avoiding unrelated build/tool children during `lsof` FD inspection.
pub fn collect_codex_ps_tree_pids(ps_output: &str, root_pid: u32) -> Vec<u32> {
    let (children_by_ppid, args_by_pid) = parse_ps_tree(ps_output);
    walk_ps_tree_pids(&children_by_ppid, &args_by_pid, root_pid)
        .into_iter()
        .filter(|pid| {
            args_by_pid
                .get(pid)
                .is_some_and(|args| is_codex_or_runtime_argv(args))
        })
        .collect()
}

/// Walks `root_pid` and all descendant PIDs breadth-first from pre-parsed `ps` maps.
fn walk_ps_tree_pids(
    children_by_ppid: &BTreeMap<u32, Vec<u32>>,
    args_by_pid: &BTreeMap<u32, &str>,
    root_pid: u32,
) -> Vec<u32> {
    if !args_by_pid.contains_key(&root_pid) && !children_by_ppid.contains_key(&root_pid) {
        return Vec::new();
    }
    let mut queue = VecDeque::new();
    let mut visited = HashSet::new();
    let mut pids = Vec::new();
    queue.push_back(root_pid);
    while let Some(pid) = queue.pop_front() {
        if !visited.insert(pid) {
            continue;
        }
        pids.push(pid);
        if let Some(children) = children_by_ppid.get(&pid) {
            for &child in children {
                if !visited.contains(&child) {
                    queue.push_back(child);
                }
            }
        }
    }
    pids
}

/// Extracts the first open Codex `rollout-*.jsonl` path under `.codex` from `lsof -Fn` output.
pub fn extract_codex_rollout_path_from_lsof(lsof_output: &str) -> Option<PathBuf> {
    for line in lsof_output.lines() {
        let Some(raw_path) = line.strip_prefix('n') else {
            continue;
        };
        let path = Path::new(raw_path.trim());
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with("rollout-")
            && name.ends_with(".jsonl")
            && path
                .components()
                .any(|comp| comp.as_os_str() == ".codex")
        {
            return Some(path.to_path_buf());
        }
    }
    None
}

/// Parses `ps -axo pid=,ppid=,args=` into `(children_by_ppid, args_by_pid)` maps.
fn parse_ps_tree(ps_output: &str) -> (BTreeMap<u32, Vec<u32>>, BTreeMap<u32, &str>) {
    let mut children_by_ppid: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut args_by_pid: BTreeMap<u32, &str> = BTreeMap::new();

    for line in ps_output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(first_ws) = trimmed.find(char::is_whitespace) else {
            continue;
        };
        let Ok(pid) = trimmed[..first_ws].parse::<u32>() else {
            continue;
        };
        let after_pid = trimmed[first_ws..].trim_start();
        let Some(second_ws) = after_pid.find(char::is_whitespace) else {
            continue;
        };
        let Ok(ppid) = after_pid[..second_ws].parse::<u32>() else {
            continue;
        };
        let args = after_pid[second_ws..].trim_start();
        if args.is_empty() {
            continue;
        }
        args_by_pid.insert(pid, args);
        children_by_ppid.entry(ppid).or_default().push(pid);
    }
    (children_by_ppid, args_by_pid)
}

/// Walks `root_pid` and its descendants breadth-first in `ps -axo pid=,ppid=,args=` output, returning every id
/// `extract` finds, shallowest first.
fn extract_from_ps_tree(
    ps_output: &str,
    root_pid: u32,
    extract: impl Fn(&str) -> Option<String>,
) -> Vec<String> {
    let (children_by_ppid, args_by_pid) = parse_ps_tree(ps_output);
    walk_ps_tree_pids(&children_by_ppid, &args_by_pid, root_pid)
        .into_iter()
        .filter_map(|pid| args_by_pid.get(&pid).and_then(|&args| extract(args)))
        .collect()
}

/// Resolves all distinct safe `agy` conversation UUIDs matching `cwd` from `last_conversations.json`,
/// checking raw paths, normalized paths without trailing slashes, `canonical_cwd`, and canonicalized keys (`PROG-038`).
pub fn resolve_agy_conversation_ids_from_map<F>(
    index_json: &str,
    cwd: &str,
    canonical_cwd: Option<&str>,
    canonicalize: F,
) -> Vec<String>
where
    F: Fn(&str) -> Option<String>,
{
    let normalized_cwd = normalize_workspace_path_key(cwd);
    if normalized_cwd.is_empty() {
        return Vec::new();
    }
    let normalized_canon = canonical_cwd.map(normalize_workspace_path_key);
    let Ok(parsed) = parse_json(index_json.trim()) else {
        return Vec::new();
    };
    let Some(map) = parsed.as_object() else {
        return Vec::new();
    };

    let mut matches = Vec::new();
    let mut push_unique = |cid: &str| {
        if is_safe_agy_conversation_id(cid) && !matches.iter().any(|existing| existing == cid) {
            matches.push(cid.to_string());
        }
    };

    for candidate_key in [Some(cwd.trim()), Some(normalized_cwd), normalized_canon]
        .into_iter()
        .flatten()
    {
        if let Some(cid) = map.get(candidate_key).and_then(JsonValue::as_str) {
            push_unique(cid);
        }
    }

    for (key, value) in map {
        let Some(cid) = value.as_str().filter(|id| is_safe_agy_conversation_id(id)) else {
            continue;
        };
        let norm_key = normalize_workspace_path_key(key);
        if norm_key == normalized_cwd || normalized_canon == Some(norm_key) {
            push_unique(cid);
            continue;
        }
        if let Some(target_canon) = normalized_canon
            && let Some(key_canon) = canonicalize(key)
            && normalize_workspace_path_key(&key_canon) == target_canon
        {
            push_unique(cid);
        }
    }
    matches
}

/// Resolves the first `agy` conversation UUID for `cwd` from `last_conversations.json`, matching raw paths,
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
    resolve_agy_conversation_ids_from_map(index_json, cwd, canonical_cwd, canonicalize)
        .into_iter()
        .next()
}

/// Reads at most the trailing `max_bytes` of `path` into a lossy UTF-8 string without loading full logs (`RULE-027`).
fn read_file_tail_bounded(path: &Path, max_bytes: usize) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let tail_start = file_len.saturating_sub(max_bytes as u64);
    file.seek(SeekFrom::Start(tail_start)).ok()?;
    let mut bytes = Vec::with_capacity(
        usize::try_from(file_len.saturating_sub(tail_start))
            .unwrap_or(max_bytes)
            .min(max_bytes),
    );
    file.take(max_bytes as u64).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Reads a transcript file's tail with a stepping window (`64 KiB -> 256 KiB -> 1 MiB`) until `parse` finds a usage record.
fn parse_file_tail_stepped<T, F>(path: &Path, mut parse: F) -> Option<T>
where
    F: FnMut(&str) -> Option<T>,
{
    let file_len = fs::metadata(path).ok()?.len();
    let mut window = AGY_TRANSCRIPT_TAIL_BYTES;
    loop {
        let tail_text = read_file_tail_bounded(path, window)?;
        if let Some(parsed) = parse(&tail_text) {
            return Some(parsed);
        }
        if file_len <= window as u64 || window >= TRANSCRIPT_MAX_TAIL_BYTES {
            return None;
        }
        window = window.saturating_mul(4).min(TRANSCRIPT_MAX_TAIL_BYTES);
    }
}

/// Reads the trailing bytes (stepping `64 KiB -> 256 KiB -> 1 MiB`) of a specific validated `agy` `conversation_id` under `home_dir`.
pub fn load_agy_session_context_for_conversation_from_home(
    home_dir: &Path,
    conversation_id: &str,
) -> Option<AgySessionContext> {
    if !is_safe_agy_conversation_id(conversation_id) {
        return None;
    }
    let transcript_path = home_dir
        .join(AGY_BRAIN_RELATIVE_PATH)
        .join(conversation_id)
        .join(AGY_TRANSCRIPT_LOG_RELATIVE_PATH);
    parse_file_tail_stepped(&transcript_path, parse_agy_transcript_context)
}

/// Reads the trailing `AGY_TRANSCRIPT_TAIL_BYTES` of an `agy` conversation transcript under `home_dir`,
/// returning both the parsed context and the resolved `conversation_id`.
fn load_agy_session_context_with_id_from_home(
    home_dir: &Path,
    cwd: &str,
    explicit_conversation_id: Option<&str>,
) -> Option<(AgySessionContext, String)> {
    if let Some(cid) = explicit_conversation_id.map(str::trim)
        && let Some(context) = load_agy_session_context_for_conversation_from_home(home_dir, cid)
    {
        return Some((context, cid.to_string()));
    }

    let trimmed_cwd = cwd.trim();
    if trimmed_cwd.is_empty() {
        return None;
    }
    let index_path = home_dir.join(AGY_LAST_CONVERSATIONS_RELATIVE_PATH);
    let index_json = fs::read_to_string(index_path).ok()?;
    let canonical_cwd = fs::canonicalize(trimmed_cwd)
        .ok()
        .and_then(|path| path.to_str().map(ToString::to_string));
    let mut candidate_ids = resolve_agy_conversation_ids_from_map(
        &index_json,
        trimmed_cwd,
        canonical_cwd.as_deref(),
        |key| {
            fs::canonicalize(key)
                .ok()
                .and_then(|path| path.to_str().map(ToString::to_string))
        },
    );
    if candidate_ids.is_empty() {
        return None;
    }
    if candidate_ids.len() > 1 {
        let mut ranked: Vec<(Option<SystemTime>, usize, String)> = candidate_ids
            .into_iter()
            .enumerate()
            .map(|(order, cid)| {
                let transcript_path = home_dir
                    .join(AGY_BRAIN_RELATIVE_PATH)
                    .join(&cid)
                    .join(AGY_TRANSCRIPT_LOG_RELATIVE_PATH);
                let mtime = fs::metadata(transcript_path)
                    .ok()
                    .and_then(|meta| meta.modified().ok());
                (mtime, order, cid)
            })
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        candidate_ids = ranked.into_iter().map(|(_, _, cid)| cid).collect();
    }
    for cid in candidate_ids {
        if let Some(context) = load_agy_session_context_for_conversation_from_home(home_dir, &cid) {
            return Some((context, cid));
        }
    }
    None
}

/// Reads the trailing `AGY_TRANSCRIPT_TAIL_BYTES` of an `agy` conversation transcript under `home_dir`,
/// preferring `explicit_conversation_id` (from per-pane `--conversation=<UUID>` argv) before falling back
/// to symlink-safe `last_conversations.json` with newest-`transcript.jsonl` mtime tie-breaking.
pub fn load_agy_session_context_from_home_with_conversation(
    home_dir: &Path,
    cwd: &str,
    explicit_conversation_id: Option<&str>,
) -> Option<AgySessionContext> {
    load_agy_session_context_with_id_from_home(home_dir, cwd, explicit_conversation_id)
        .map(|(ctx, _)| ctx)
}

/// Reads an `agy` conversation's context snapshot and attaches its resolved `conversation_id` as `agent_session_id`.
pub fn load_agy_agent_context_from_home_with_conversation(
    home_dir: &Path,
    cwd: &str,
    explicit_conversation_id: Option<&str>,
) -> Option<AgentContextSnapshot> {
    let (ctx, cid) =
        load_agy_session_context_with_id_from_home(home_dir, cwd, explicit_conversation_id)?;
    let mut snapshot = ctx.to_agent_context_snapshot();
    snapshot.agent_session_id = Some(cid);
    Some(snapshot)
}

/// Reads the trailing `AGY_TRANSCRIPT_TAIL_BYTES` of the active `agy` conversation transcript under `home_dir`
/// for `cwd`, resolving symlink aliases via `fs::canonicalize` and preferring the newest transcript on duplicates.
pub fn load_agy_session_context_from_home(home_dir: &Path, cwd: &str) -> Option<AgySessionContext> {
    load_agy_session_context_from_home_with_conversation(home_dir, cwd, None)
}

/// Computes rounded context occupancy percentage (`0..=100`) from `(tokens, window)`.
fn compute_context_percent(tokens: u64, window: u64) -> u8 {
    if window == 0 {
        return 0;
    }
    ((tokens as f64 / window as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8
}

/// Computes rounded Codex context occupancy percentage (`0..=100`) matching `codex-rs`
/// (`BASELINE_TOKENS = 12_000` when `window > 12_000`).
fn compute_codex_context_percent(tokens: u64, window: u64) -> u8 {
    if window == 0 {
        return 0;
    }
    if window <= CODEX_BASELINE_TOKENS {
        return compute_context_percent(tokens, window);
    }
    let effective_window = window - CODEX_BASELINE_TOKENS;
    let used = tokens.saturating_sub(CODEX_BASELINE_TOKENS);
    let remaining = effective_window.saturating_sub(used);
    let remaining_pct = ((remaining as f64 / effective_window as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8;
    100u8.saturating_sub(remaining_pct)
}

/// Extracts Codex reasoning effort from `payload.effort` or `payload.collaboration_mode.settings.reasoning_effort`.
fn extract_codex_effort_from_payload(payload: &JsonValue) -> Option<String> {
    fn non_empty(val: Option<&JsonValue>) -> Option<&str> {
        val.and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|e| !e.is_empty())
    }
    non_empty(payload.get("effort"))
        .or_else(|| {
            non_empty(
                payload
                    .get("collaboration_mode")
                    .and_then(|cm| cm.get("settings"))
                    .and_then(|s| s.get("reasoning_effort")),
            )
        })
        .map(str::to_ascii_lowercase)
}

/// Parses an integer Unix epoch or RFC-3339 string `resets_at` field from Codex rate-limit JSON.
fn parse_codex_resets_at(value: Option<&JsonValue>) -> Option<i64> {
    let val = value?;
    val.as_i64()
        .or_else(|| val.as_str().and_then(parse_rfc3339_utc_epoch))
}

/// Parses one Codex `rate_limits.primary` or `rate_limits.secondary` JSON object.
fn parse_codex_rate_limit_window(value: Option<&JsonValue>) -> Option<CodexRateLimitWindow> {
    let obj = value?;
    let used = obj.get("used_percent").and_then(JsonValue::as_f64)?;
    if !used.is_finite() {
        return None;
    }
    Some(CodexRateLimitWindow {
        used_percent: (used as f32).clamp(0.0, 100.0),
        resets_at_epoch_secs: parse_codex_resets_at(obj.get("resets_at")),
    })
}

/// Parses the trailing slice of a Codex CLI `rollout-*.jsonl` log for strictly numeric last-turn
/// context occupancy (`info.last_token_usage`, never cumulative `total_token_usage`), `model_context_window`,
/// `rate_limits.primary`/`secondary`, and `model`/`effort` metadata.
///
/// Treats pre-compaction `last_token_usage` as stale if a `context_compacted` / `compacted` event appears
/// after the last `token_count`.
pub fn parse_codex_rollout_tail(jsonl_tail: &str) -> Option<CodexSessionTelemetry> {
    let mut raw_model: Option<String> = None;
    let mut explicit_effort: Option<String> = None;
    let mut last_tokens: Option<u64> = None;
    let mut context_window: Option<u64> = None;
    let mut compacted_after_last_tokens = false;
    let mut primary_rate_limit: Option<CodexRateLimitWindow> = None;
    let mut secondary_rate_limit: Option<CodexRateLimitWindow> = None;

    for line in jsonl_tail.lines().rev() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(root) = parse_json(trimmed) else {
            continue;
        };
        let top_type = root.get("type").and_then(JsonValue::as_str);
        let payload = root.get("payload").unwrap_or(&root);
        let payload_type = payload.get("type").and_then(JsonValue::as_str);

        if (payload_type == Some("context_compacted")
            || matches!(top_type, Some("context_compacted" | "compacted")))
            && last_tokens.is_none()
        {
            compacted_after_last_tokens = true;
        }

        if matches!(top_type, Some("turn_context" | "session_meta")) {
            if raw_model.is_none()
                && let Some(model) = payload
                    .get("model")
                    .and_then(JsonValue::as_str)
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
            {
                raw_model = Some(model.to_string());
            }
            if explicit_effort.is_none()
                && let Some(effort) = extract_codex_effort_from_payload(payload)
            {
                explicit_effort = Some(effort);
            }
        }

        if payload_type == Some("token_count") || top_type == Some("token_count") {
            if last_tokens.is_none()
                && !compacted_after_last_tokens
                && let Some(info) = payload.get("info")
                && let Some(last_usage) = info.get("last_token_usage")
            {
                // In OpenAI's API, `cached_input_tokens` is a subset of `input_tokens`; never add them.
                let input = last_usage.get("input_tokens").and_then(JsonValue::as_u64);
                let output = last_usage
                    .get("output_tokens")
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(0);
                let cached = last_usage
                    .get("cached_input_tokens")
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(0);
                let total = last_usage.get("total_tokens").and_then(JsonValue::as_u64);
                let occupied = match total {
                    Some(t) if t > 0 => Some(t),
                    _ => input
                        .map(|inp| inp.saturating_add(output))
                        .or_else(|| (cached > 0).then_some(cached.saturating_add(output)))
                        .or(total),
                };
                if let Some(tokens) = occupied {
                    last_tokens = Some(tokens);
                    context_window = info
                        .get("model_context_window")
                        .and_then(JsonValue::as_u64)
                        .filter(|&w| w > 0);
                }
            }
            if primary_rate_limit.is_none()
                && secondary_rate_limit.is_none()
                && let Some(rate_limits) = payload.get("rate_limits")
            {
                let primary = parse_codex_rate_limit_window(rate_limits.get("primary"));
                let secondary = parse_codex_rate_limit_window(rate_limits.get("secondary"));
                if primary.is_some() || secondary.is_some() {
                    primary_rate_limit = primary;
                    secondary_rate_limit = secondary;
                }
            }
        }
    }

    if last_tokens.is_none() && primary_rate_limit.is_none() && secondary_rate_limit.is_none() {
        return None;
    }

    let (model_label, parsed_effort) = match raw_model
        .as_deref()
        .and_then(split_agent_model_label_and_effort)
    {
        Some((label, eff)) => (Some(label), eff),
        None => (None, None),
    };
    let effort_label = explicit_effort.or(parsed_effort);

    let context = last_tokens.map(|tokens| {
        // Codex's window comes only from its own log; missing means unknown (`0`), never an assumed default.
        let window = context_window.unwrap_or(0);
        AgentContextSnapshot {
            context_used_percent: compute_codex_context_percent(tokens, window),
            context_tokens: tokens,
            context_window: window,
            formatted_tokens: format_compact_tokens(tokens),
            model_label,
            effort_label,
            raw_model: raw_model.clone(),
            agent_session_id: None,
        }
    });

    Some(CodexSessionTelemetry {
        context,
        primary_rate_limit,
        secondary_rate_limit,
        model: raw_model,
    })
}

/// Recursively collects `(mtime, path)` for `rollout-*.jsonl` files under `dir` up to `max_depth`.
fn collect_codex_rollout_files(
    dir: &Path,
    depth: usize,
    out: &mut Vec<(Option<SystemTime>, PathBuf)>,
) {
    if depth > CODEX_MAX_WALK_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_codex_rollout_files(&path, depth + 1, out);
        } else if file_type.is_file()
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.starts_with("rollout-")
            && name.ends_with(".jsonl")
        {
            let mtime = entry.metadata().ok().and_then(|m| m.modified().ok());
            out.push((mtime, path));
        }
    }
}

/// Returns `true` when `candidate_cwd` matches `normalized_cwd` or `canonical_cwd` (symlink-safe).
fn workspace_paths_match(
    candidate_cwd: &str,
    normalized_cwd: &str,
    canonical_cwd: Option<&str>,
) -> bool {
    let norm_cand = normalize_workspace_path_key(candidate_cwd);
    if norm_cand.is_empty() {
        return false;
    }
    if norm_cand == normalized_cwd || canonical_cwd == Some(norm_cand) {
        return true;
    }
    if let Some(target_canon) = canonical_cwd
        && let Ok(cand_canon_path) = fs::canonicalize(norm_cand)
        && let Some(cand_canon) = cand_canon_path.to_str()
    {
        return normalize_workspace_path_key(cand_canon) == target_canon;
    }
    false
}

/// Parsed metadata extracted from the leading `CODEX_HEAD_SCAN_BYTES` of a Codex rollout file.
struct CodexRolloutHeadMeta {
    session_id: Option<String>,
    cwd: Option<String>,
    model: Option<String>,
    effort: Option<String>,
}

/// Reads up to `CODEX_HEAD_SCAN_BYTES` from `path` to extract `session_meta` `id`, `cwd`, `model`, and `effort`.
fn read_codex_rollout_head_meta(path: &Path) -> Option<CodexRolloutHeadMeta> {
    let file = File::open(path).ok()?;
    let mut head_bytes = Vec::with_capacity(CODEX_HEAD_SCAN_BYTES);
    file.take(CODEX_HEAD_SCAN_BYTES as u64)
        .read_to_end(&mut head_bytes)
        .ok()?;
    let head_text = String::from_utf8_lossy(&head_bytes);
    let mut meta = CodexRolloutHeadMeta {
        session_id: None,
        cwd: None,
        model: None,
        effort: None,
    };
    for line in head_text.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(obj) = parse_json(trimmed) else {
            continue;
        };
        let payload = obj.get("payload").unwrap_or(&obj);
        if meta.session_id.is_none()
            && let Some(id) = payload
                .get("id")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            meta.session_id = Some(id.to_string());
        }
        if meta.cwd.is_none()
            && let Some(entry_cwd) = payload
                .get("cwd")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            meta.cwd = Some(entry_cwd.to_string());
        }
        if meta.model.is_none()
            && let Some(model) = payload
                .get("model")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|m| !m.is_empty())
        {
            meta.model = Some(model.to_string());
        }
        if meta.effort.is_none() {
            meta.effort = extract_codex_effort_from_payload(payload);
        }
    }
    Some(meta)
}

/// Parses a Codex rollout file's tail, stepping from `AGY_TRANSCRIPT_TAIL_BYTES` (64 KiB) up to
/// `CODEX_ROLLOUT_MAX_TAIL_BYTES` (512 KiB) when a large tool output pushes `last_token_usage` past 64 KiB.
fn load_codex_rollout_with_head_fallback(
    path: &Path,
    head_model: Option<String>,
    head_effort: Option<String>,
    head_session_id: Option<String>,
) -> Option<CodexSessionTelemetry> {
    let file_len = fs::metadata(path).ok()?.len();
    let mut window = AGY_TRANSCRIPT_TAIL_BYTES;
    let mut parsed: Option<CodexSessionTelemetry> = None;
    loop {
        let tail_text = read_file_tail_bounded(path, window)?;
        if let Some(found) = parse_codex_rollout_tail(&tail_text) {
            let has_context = found.context.is_some();
            parsed = Some(found);
            if has_context {
                break;
            }
        }
        if file_len <= window as u64 || window >= CODEX_ROLLOUT_MAX_TAIL_BYTES {
            break;
        }
        window = (window * 2).min(CODEX_ROLLOUT_MAX_TAIL_BYTES);
    }
    let mut parsed = parsed?;
    if parsed.model.is_none() && head_model.is_some() {
        parsed.model = head_model.clone();
        if let Some(ctx) = parsed.context.as_mut() {
            if let Some((label, eff)) = head_model
                .as_deref()
                .and_then(split_agent_model_label_and_effort)
            {
                ctx.model_label = Some(label);
                if ctx.effort_label.is_none() {
                    ctx.effort_label = head_effort.clone().or(eff);
                }
            }
            ctx.raw_model = head_model;
        }
    }
    if let Some(ctx) = parsed.context.as_mut() {
        if ctx.effort_label.is_none() && head_effort.is_some() {
            ctx.effort_label = head_effort;
        }
        if ctx.agent_session_id.is_none() && head_session_id.is_some() {
            ctx.agent_session_id = head_session_id;
        }
    }
    Some(parsed)
}

/// Reads structured context and rate-limit telemetry directly from a specific Codex `rollout-*.jsonl` path
/// (for example, an open rollout FD detected for a local Codex pane).
pub fn load_codex_session_telemetry_from_rollout_path(
    path: &Path,
) -> Option<CodexSessionTelemetry> {
    let head = read_codex_rollout_head_meta(path)?;
    load_codex_rollout_with_head_fallback(path, head.model, head.effort, head.session_id)
}

/// Reads Codex CLI `rollout-*.jsonl` telemetry under `home_dir/.codex/sessions`, preferring an explicit
/// per-pane `explicit_session_id` (from `codex resume <uuid>`) before falling back to the newest rollout
/// matching `cwd` (symlink-safe).
pub fn load_codex_session_telemetry_from_home_with_session(
    home_dir: &Path,
    cwd: &str,
    explicit_session_id: Option<&str>,
) -> Option<CodexSessionTelemetry> {
    let sessions_dir = home_dir.join(CODEX_SESSIONS_RELATIVE_PATH);
    if !sessions_dir.is_dir() {
        return None;
    }
    let mut files = Vec::new();
    collect_codex_rollout_files(&sessions_dir, 0, &mut files);
    files.sort_by_key(|a| std::cmp::Reverse(a.0));

    let validated_sid = explicit_session_id
        .map(str::trim)
        .filter(|s| is_valid_agy_conversation_uuid(s));

    if let Some(sid) = validated_sid {
        let suffix = format!("-{sid}.jsonl");
        if let Some((_, path)) = files.iter().find(|(_, p)| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.ends_with(&suffix))
        }) && let Some(parsed) = load_codex_session_telemetry_from_rollout_path(path)
        {
            return Some(parsed);
        }
    }

    let normalized_cwd = normalize_workspace_path_key(cwd);
    let canonical_cwd = (!normalized_cwd.is_empty())
        .then(|| {
            fs::canonicalize(normalized_cwd)
                .ok()
                .and_then(|path| path.to_str().map(ToString::to_string))
        })
        .flatten();
    let canonical_norm = canonical_cwd.as_deref().map(normalize_workspace_path_key);

    // Single pass over the most recent rollouts: prefer head session_id match, remembering newest cwd match.
    let mut cwd_fallback: Option<(PathBuf, Option<String>, Option<String>, Option<String>)> = None;
    for (_, path) in files.into_iter().take(CODEX_MAX_RECENT_ROLLOUTS) {
        let Some(head) = read_codex_rollout_head_meta(&path) else {
            continue;
        };
        if let Some(sid) = validated_sid
            && head.session_id.as_deref() == Some(sid)
            && let Some(parsed) = load_codex_rollout_with_head_fallback(
                &path,
                head.model.clone(),
                head.effort.clone(),
                head.session_id.clone(),
            )
        {
            return Some(parsed);
        }
        if !normalized_cwd.is_empty()
            && head.cwd.as_deref().is_some_and(|entry_cwd| {
                workspace_paths_match(entry_cwd, normalized_cwd, canonical_norm)
            })
        {
            if validated_sid.is_none() {
                if let Some(parsed) = load_codex_rollout_with_head_fallback(
                    &path,
                    head.model,
                    head.effort,
                    head.session_id,
                ) {
                    return Some(parsed);
                }
            } else if cwd_fallback.is_none() {
                cwd_fallback = Some((path, head.model, head.effort, head.session_id));
            }
        }
    }
    let (path, head_model, head_effort, head_session_id) = cwd_fallback?;
    load_codex_rollout_with_head_fallback(&path, head_model, head_effort, head_session_id)
}

/// Reads the newest Codex CLI `rollout-*.jsonl` under `home_dir/.codex/sessions` matching `cwd`
/// (symlink-safe), extracting strictly numeric context occupancy and 5h/7d rate limits.
pub fn load_codex_session_telemetry_from_home(
    home_dir: &Path,
    cwd: &str,
) -> Option<CodexSessionTelemetry> {
    load_codex_session_telemetry_from_home_with_session(home_dir, cwd, None)
}

/// Parses the trailing slice of a Claude Code project JSONL log bottom-up for the latest non-sidechain
/// assistant turn carrying numeric `message.usage` (`input_tokens + cache_creation_input_tokens +
/// cache_read_input_tokens`) and `message.model`. Infers `context_window` from `message.model` via
/// `claude_context_window_for_model` when no runtime `context_window_size` is provided (`#484`).
pub fn parse_claude_transcript_tail(jsonl_tail: &str) -> Option<AgentContextSnapshot> {
    for line in jsonl_tail.lines().rev() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(root) = parse_json(trimmed) else {
            continue;
        };
        if root.get("isSidechain").and_then(JsonValue::as_bool) == Some(true) {
            continue;
        }
        if let Some(kind) = root.get("type").and_then(JsonValue::as_str)
            && kind != "assistant"
        {
            continue;
        }
        let Some(message) = root.get("message") else {
            continue;
        };
        let raw_model = message
            .get("model")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|m| !m.is_empty());
        if raw_model == Some("<synthetic>") {
            continue;
        }
        let Some(usage) = message.get("usage") else {
            continue;
        };
        let input_tokens = usage.get("input_tokens").and_then(JsonValue::as_u64);
        let cache_creation = usage
            .get("cache_creation_input_tokens")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0);
        let cache_read = usage
            .get("cache_read_input_tokens")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0);
        if input_tokens.is_none() && cache_creation == 0 && cache_read == 0 {
            continue;
        }
        let context_tokens = input_tokens
            .unwrap_or(0)
            .saturating_add(cache_creation)
            .saturating_add(cache_read);
        let context_window = claude_context_window_for_model(raw_model);
        let (model_label, effort_label) =
            match raw_model.and_then(split_agent_model_label_and_effort) {
                Some((label, eff)) => (Some(label), eff),
                None => (None, None),
            };
        return Some(AgentContextSnapshot {
            context_used_percent: compute_context_percent(context_tokens, context_window),
            context_tokens,
            context_window,
            formatted_tokens: format_compact_tokens(context_tokens),
            model_label,
            effort_label,
            raw_model: raw_model.map(ToString::to_string),
            agent_session_id: None,
        });
    }
    None
}

/// Relative directory under `$HOME` storing per-session structured telemetry written by
/// Claude Code `statusLine` and lifecycle hooks (`0o700` dir, `0o600` atomic JSON files, `#484`).
pub const CLAUDE_TELEMETRY_RELATIVE_DIR: &str =
    "Library/Application Support/owo/mux/claude-telemetry";
/// Maximum active subagent IDs tracked in `ClaudeHookTelemetryState` (`PROG-051`).
const MAX_TRACKED_CLAUDE_SUBAGENT_IDS: usize = 64;
/// Maximum byte size accepted when reading a per-session Claude telemetry JSON file (`RULE-027`).
const MAX_CLAUDE_TELEMETRY_FILE_BYTES: u64 = 64 * 1024;

/// Structured per-session state persisted by Claude Code's `statusLine` command and lifecycle hooks (`#484`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClaudeHookTelemetryState {
    /// Monotonic write sequence incremented on every hook or statusLine update.
    pub seq: u64,
    /// Monotonic sequence incremented strictly on lifecycle hook transitions (never on `statusLine` ticks),
    /// preventing periodic `statusLine` refreshes from replaying stale `lifecycle_state`.
    pub lifecycle_seq: u64,
    /// Monotonic sequence incremented only when conversation context is explicitly reset
    /// (`SessionStart` with source `"clear"`/`"resume"` or a `claude_session_id` change),
    /// so lifecycle hooks with `context == None` never wipe existing Layer 1/2/3 context telemetry.
    pub context_reset_seq: u64,
    /// Wall-clock epoch milliseconds when this state was last updated.
    pub updated_at_ms: u64,
    /// Wall-clock epoch milliseconds when `rate_limits` were last updated by `statusLine`.
    pub rate_limits_updated_at_ms: Option<u64>,
    /// Authoritative Claude Code session UUID (updates cleanly on `/clear` and `/resume`).
    pub claude_session_id: Option<String>,
    /// Authoritative Claude Code JSONL transcript path reported by hooks or `statusLine`.
    pub transcript_path: Option<String>,
    /// Latest Layer-1 lifecycle state (`"working"`, `"blocked"`, `"idle"`, `"done"`).
    pub lifecycle_state: Option<String>,
    /// Exact count of currently active Claude subagents (`SubagentStart` / `SubagentStop`).
    pub active_subagents: u16,
    /// Bounded set of active subagent IDs when Claude supplies `agent_id`.
    pub active_subagent_ids: Vec<String>,
    /// Structured context occupancy from `statusLine`, when reported.
    pub context: Option<AgentContextSnapshot>,
    /// Optional 5-hour rate limit utilization percentage from `statusLine.rate_limits.five_hour`.
    pub five_hour_used_percent: Option<f32>,
    /// Optional 5-hour rate limit reset timestamp (Unix epoch seconds).
    pub five_hour_resets_at: Option<i64>,
    /// Optional 7-day rate limit utilization percentage from `statusLine.rate_limits.seven_day`.
    pub seven_day_used_percent: Option<f32>,
    /// Optional 7-day rate limit reset timestamp (Unix epoch seconds).
    pub seven_day_resets_at: Option<i64>,
}

/// Validates and parses an `OWO_MUX_SESSION_ID` environment value into a non-zero `u64` (`RULE-027`).
pub fn parse_owo_mux_session_id_env(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<u64>().ok().filter(|&id| id > 0)
}

/// Returns the per-session Claude telemetry JSON path under `home_dir` for `owo_session_id`.
pub fn claude_telemetry_session_path(home_dir: &Path, owo_session_id: u64) -> PathBuf {
    home_dir
        .join(CLAUDE_TELEMETRY_RELATIVE_DIR)
        .join(format!("session-{owo_session_id}.json"))
}

/// Extracts a Unix epoch timestamp in seconds from either a numeric JSON field or an RFC-3339 string.
fn parse_json_epoch_secs(value: &JsonValue) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| {
            value
                .as_f64()
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|v| v.round() as i64)
        })
        .or_else(|| value.as_str().and_then(parse_rfc3339_utc_epoch))
}

/// Extracts a clean path string free of control characters and empty whitespace.
fn sanitize_claude_transcript_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    Some(trimmed.to_string())
}

impl ClaudeHookTelemetryState {
    /// Maps `lifecycle_state` into the Layer-1 `ProgramStatusState` consumed by `SessionStateDetector`.
    pub fn lifecycle_program_status_state(&self) -> Option<ProgramStatusState> {
        match self.lifecycle_state.as_deref()? {
            "working" => Some(ProgramStatusState::Working),
            "blocked" => Some(ProgramStatusState::Blocked),
            "idle" => Some(ProgramStatusState::Idle),
            "done" => Some(ProgramStatusState::Done),
            _ => None,
        }
    }

    /// Projects this state into a Layer-1 `SessionTelemetry` update (context + exact `active_subagents`).
    pub fn to_session_telemetry(&self) -> SessionTelemetry {
        let mut telemetry = self
            .context
            .as_ref()
            .map(AgentContextSnapshot::to_session_telemetry)
            .unwrap_or_default();
        telemetry.active_subagents = Some(self.active_subagents);
        telemetry
    }

    /// Projects `rate_limits` reported by Claude's `statusLine` into `AgentUsageMetrics` relative to `now_epoch_secs`.
    pub fn to_usage_metrics(&self, now_epoch_secs: i64) -> Option<AgentUsageMetrics> {
        if self.five_hour_used_percent.is_none() && self.seven_day_used_percent.is_none() {
            return None;
        }
        let (five_hour_percent, five_hour_reset, five_hour_disabled) =
            match self.five_hour_used_percent {
                Some(pct) => (
                    pct.clamp(0.0, 100.0),
                    format_reset_countdown(self.five_hour_resets_at, now_epoch_secs),
                    false,
                ),
                None => (0.0, String::new(), true),
            };
        let (seven_day_percent, seven_day_reset, seven_day_reset_epoch) =
            match self.seven_day_used_percent {
                Some(pct) => (
                    pct.clamp(0.0, 100.0),
                    format_reset_countdown(self.seven_day_resets_at, now_epoch_secs),
                    self.seven_day_resets_at,
                ),
                None => (0.0, String::new(), None),
            };
        let pace_percent = compute_weekly_pace_percent(
            f64::from(seven_day_percent),
            seven_day_reset_epoch,
            now_epoch_secs,
        );
        let recorded_epoch_secs = self
            .rate_limits_updated_at_ms
            .or((self.updated_at_ms > 0).then_some(self.updated_at_ms))
            .map(|ms| (ms / 1_000) as i64)
            .unwrap_or(0);
        Some(AgentUsageMetrics {
            epoch_secs: recorded_epoch_secs,
            five_hour_percent,
            five_hour_reset,
            seven_day_percent,
            seven_day_reset,
            pace_percent,
            five_hour_disabled,
            five_hour_unavailable: false,
        })
    }

    /// Applies a Claude Code `statusLine` stdin JSON payload onto `self`, updating `session_id`,
    /// `transcript_path`, `context` (`model`, `used_percentage`, `context_window_size`, `current_usage`),
    /// and `rate_limits`. Returns `true` when `raw_json` parsed as a JSON object.
    pub fn apply_claude_status_line_json(&mut self, raw_json: &str, now_ms: u64) -> bool {
        let Ok(root) = parse_json(raw_json.trim()) else {
            return false;
        };
        if root.as_object().is_none() {
            return false;
        }
        if self.apply_session_identity(&root) {
            self.context_reset_seq = self.context_reset_seq.saturating_add(1);
        }

        let raw_model_id = root
            .get("model")
            .and_then(|m| {
                m.get("id")
                    .and_then(JsonValue::as_str)
                    .or_else(|| m.as_str())
                    .or_else(|| m.get("display_name").and_then(JsonValue::as_str))
            })
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let display_model = root
            .get("model")
            .and_then(|m| m.get("display_name"))
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let effort_from_root = root
            .get("effort")
            .and_then(|e| e.get("level").and_then(JsonValue::as_str).or_else(|| e.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());

        if let Some(cw) = root.get("context_window") {
            let used_pct = cw
                .get("used_percentage")
                .and_then(JsonValue::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|v| v.round().clamp(0.0, 100.0) as u8);
            let explicit_window = cw
                .get("context_window_size")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            let context_window = if explicit_window > 0 {
                explicit_window
            } else {
                claude_context_window_for_model(raw_model_id)
            };
            let current_usage_tokens = cw.get("current_usage").and_then(|u| {
                let input = u.get("input_tokens").and_then(JsonValue::as_u64);
                let cache_create = u
                    .get("cache_creation_input_tokens")
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(0);
                let cache_read = u
                    .get("cache_read_input_tokens")
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(0);
                if input.is_none() && cache_create == 0 && cache_read == 0 {
                    None
                } else {
                    Some(
                        input
                            .unwrap_or(0)
                            .saturating_add(cache_create)
                            .saturating_add(cache_read),
                    )
                }
            });
            if used_pct.is_some() || current_usage_tokens.is_some() {
                let context_tokens = current_usage_tokens.unwrap_or(0);
                let context_used_percent = used_pct
                    .unwrap_or_else(|| compute_context_percent(context_tokens, context_window));
                let (model_label, parsed_effort) =
                    match raw_model_id.and_then(split_agent_model_label_and_effort) {
                        Some((label, eff)) => (Some(label), eff),
                        None => (display_model.map(ToString::to_string), None),
                    };
                self.context = Some(AgentContextSnapshot {
                    context_used_percent,
                    context_tokens,
                    context_window,
                    formatted_tokens: if context_tokens > 0 {
                        format_compact_tokens(context_tokens)
                    } else {
                        String::new()
                    },
                    model_label,
                    effort_label: effort_from_root.or(parsed_effort),
                    raw_model: raw_model_id.map(ToString::to_string),
                    agent_session_id: self.claude_session_id.clone(),
                });
            }
        }

        if let Some(rl) = root.get("rate_limits") {
            let mut rate_limit_updated = false;
            if let Some(five) = rl.get("five_hour") {
                if let Some(pct) = five
                    .get("used_percentage")
                    .and_then(JsonValue::as_f64)
                    .filter(|v| v.is_finite())
                {
                    self.five_hour_used_percent = Some((pct as f32).clamp(0.0, 100.0));
                    rate_limit_updated = true;
                }
                if let Some(reset) = five.get("resets_at").and_then(parse_json_epoch_secs) {
                    self.five_hour_resets_at = Some(reset);
                    rate_limit_updated = true;
                }
            }
            if let Some(seven) = rl.get("seven_day") {
                if let Some(pct) = seven
                    .get("used_percentage")
                    .and_then(JsonValue::as_f64)
                    .filter(|v| v.is_finite())
                {
                    self.seven_day_used_percent = Some((pct as f32).clamp(0.0, 100.0));
                    rate_limit_updated = true;
                }
                if let Some(reset) = seven.get("resets_at").and_then(parse_json_epoch_secs) {
                    self.seven_day_resets_at = Some(reset);
                    rate_limit_updated = true;
                }
            }
            if rate_limit_updated {
                self.rate_limits_updated_at_ms = Some(now_ms);
            }
        }

        self.seq = self.seq.saturating_add(1);
        self.updated_at_ms = now_ms;
        true
    }

    /// Applies one Claude Code lifecycle hook event (`SessionStart`, `UserPromptSubmit`, `PreToolUse`,
    /// `PostToolUse`, `SubagentStart`, `SubagentStop`, `Notification`, `Stop`) onto `self`.
    pub fn apply_claude_lifecycle_hook_json(
        &mut self,
        event: &str,
        raw_json: &str,
        now_ms: u64,
    ) -> bool {
        let parsed = parse_json(raw_json.trim()).ok();
        let mut context_reset = false;
        if let Some(root) = parsed.as_ref() {
            context_reset |= self.apply_session_identity(root);
        }
        let agent_id = parsed
            .as_ref()
            .and_then(|r| r.get("agent_id"))
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 128);

        match event {
            "SessionStart" => {
                let source = parsed
                    .as_ref()
                    .and_then(|r| r.get("source"))
                    .and_then(JsonValue::as_str)
                    .map(str::trim);
                if matches!(source, Some("clear" | "resume")) {
                    self.active_subagents = 0;
                    self.active_subagent_ids.clear();
                    self.context = None;
                    context_reset = true;
                }
                self.lifecycle_state = Some("idle".to_string());
            }
            "UserPromptSubmit" | "PreToolUse" | "PostToolUse" => {
                self.lifecycle_state = Some("working".to_string());
            }
            "SubagentStart" => {
                if let Some(id) = agent_id {
                    if !self.active_subagent_ids.iter().any(|existing| existing == id)
                        && self.active_subagent_ids.len() < MAX_TRACKED_CLAUDE_SUBAGENT_IDS
                    {
                        self.active_subagent_ids.push(id.to_string());
                    }
                    self.active_subagents = self
                        .active_subagent_ids
                        .len()
                        .try_into()
                        .unwrap_or(u16::MAX);
                } else {
                    self.active_subagents = self.active_subagents.saturating_add(1);
                }
                self.lifecycle_state = Some("working".to_string());
            }
            "SubagentStop" => {
                if let Some(id) = agent_id {
                    if let Some(pos) = self
                        .active_subagent_ids
                        .iter()
                        .position(|existing| existing == id)
                    {
                        self.active_subagent_ids.remove(pos);
                        self.active_subagents = self
                            .active_subagent_ids
                            .len()
                            .try_into()
                            .unwrap_or(u16::MAX);
                    } else {
                        self.active_subagents = self.active_subagents.saturating_sub(1);
                    }
                } else {
                    self.active_subagents = self.active_subagents.saturating_sub(1);
                }
            }
            "Notification" => {
                let kind = parsed
                    .as_ref()
                    .and_then(|r| r.get("notification_type"))
                    .and_then(JsonValue::as_str)
                    .map(str::trim);
                match kind {
                    Some("idle_prompt") => self.lifecycle_state = Some("idle".to_string()),
                    Some("auth_success") => {}
                    _ => self.lifecycle_state = Some("blocked".to_string()),
                }
            }
            "Stop" => {
                self.active_subagents = 0;
                self.active_subagent_ids.clear();
                self.lifecycle_state = Some("done".to_string());
            }
            _ => return false,
        }

        if context_reset {
            self.context_reset_seq = self.context_reset_seq.saturating_add(1);
        }
        self.seq = self.seq.saturating_add(1);
        self.lifecycle_seq = self.lifecycle_seq.saturating_add(1);
        self.updated_at_ms = now_ms;
        true
    }

    /// Updates `claude_session_id` and `transcript_path` from a hook or statusLine JSON object,
    /// resetting stale context/subagents whenever Claude switches to a new conversation UUID (`/clear`, `/resume`).
    /// Returns `true` when an existing conversation UUID was replaced and context was reset.
    fn apply_session_identity(&mut self, root: &JsonValue) -> bool {
        let mut context_reset = false;
        if let Some(sid) = root
            .get("session_id")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| is_valid_agy_conversation_uuid(s))
            && self.claude_session_id.as_deref() != Some(sid)
        {
            if self.claude_session_id.is_some() {
                self.active_subagents = 0;
                self.active_subagent_ids.clear();
                self.context = None;
                context_reset = true;
            }
            self.claude_session_id = Some(sid.to_string());
        }
        if let Some(path) = root
            .get("transcript_path")
            .and_then(JsonValue::as_str)
            .and_then(sanitize_claude_transcript_path)
        {
            self.transcript_path = Some(path);
        }
        context_reset
    }

    /// Serializes this state as a compact JSON string for atomic per-session storage.
    pub fn to_json_string(&self) -> String {
        let mut map = BTreeMap::new();
        map.insert("seq".to_string(), JsonValue::Integer(self.seq as i64));
        map.insert(
            "lifecycle_seq".to_string(),
            JsonValue::Integer(self.lifecycle_seq as i64),
        );
        map.insert(
            "context_reset_seq".to_string(),
            JsonValue::Integer(self.context_reset_seq as i64),
        );
        map.insert(
            "updated_at_ms".to_string(),
            JsonValue::Integer(self.updated_at_ms as i64),
        );
        if let Some(ts) = self.rate_limits_updated_at_ms {
            map.insert(
                "rate_limits_updated_at_ms".to_string(),
                JsonValue::Integer(ts as i64),
            );
        }
        if let Some(sid) = &self.claude_session_id {
            map.insert(
                "claude_session_id".to_string(),
                JsonValue::String(sid.clone()),
            );
        }
        if let Some(path) = &self.transcript_path {
            map.insert(
                "transcript_path".to_string(),
                JsonValue::String(path.clone()),
            );
        }
        if let Some(state) = &self.lifecycle_state {
            map.insert(
                "lifecycle_state".to_string(),
                JsonValue::String(state.clone()),
            );
        }
        map.insert(
            "active_subagents".to_string(),
            JsonValue::Integer(i64::from(self.active_subagents)),
        );
        if !self.active_subagent_ids.is_empty() {
            map.insert(
                "active_subagent_ids".to_string(),
                JsonValue::Array(
                    self.active_subagent_ids
                        .iter()
                        .cloned()
                        .map(JsonValue::String)
                        .collect(),
                ),
            );
        }
        if let Some(ctx) = &self.context {
            let mut ctx_map = BTreeMap::new();
            ctx_map.insert(
                "context_used_percent".to_string(),
                JsonValue::Integer(i64::from(ctx.context_used_percent)),
            );
            ctx_map.insert(
                "context_tokens".to_string(),
                JsonValue::Integer(ctx.context_tokens as i64),
            );
            ctx_map.insert(
                "context_window".to_string(),
                JsonValue::Integer(ctx.context_window as i64),
            );
            if let Some(label) = &ctx.model_label {
                ctx_map.insert("model_label".to_string(), JsonValue::String(label.clone()));
            }
            if let Some(effort) = &ctx.effort_label {
                ctx_map.insert(
                    "effort_label".to_string(),
                    JsonValue::String(effort.clone()),
                );
            }
            if let Some(raw_model) = &ctx.raw_model {
                ctx_map.insert(
                    "raw_model".to_string(),
                    JsonValue::String(raw_model.clone()),
                );
            }
            map.insert("context".to_string(), JsonValue::Object(ctx_map));
        }
        if let Some(pct) = self.five_hour_used_percent {
            map.insert(
                "five_hour_used_percent".to_string(),
                JsonValue::Float(f64::from(pct)),
            );
        }
        if let Some(ts) = self.five_hour_resets_at {
            map.insert("five_hour_resets_at".to_string(), JsonValue::Integer(ts));
        }
        if let Some(pct) = self.seven_day_used_percent {
            map.insert(
                "seven_day_used_percent".to_string(),
                JsonValue::Float(f64::from(pct)),
            );
        }
        if let Some(ts) = self.seven_day_resets_at {
            map.insert("seven_day_resets_at".to_string(), JsonValue::Integer(ts));
        }
        JsonValue::Object(map).to_json_string()
    }

    /// Parses a persisted per-session JSON file back into `ClaudeHookTelemetryState`.
    pub fn from_json_str(raw: &str) -> Option<Self> {
        let root = parse_json(raw.trim()).ok()?;
        root.as_object()?;
        let context = root.get("context").and_then(|c| {
            c.as_object()?;
            let context_tokens = c
                .get("context_tokens")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            let context_window = c
                .get("context_window")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            let context_used_percent = c
                .get("context_used_percent")
                .and_then(JsonValue::as_u64)
                .map(|v| v.min(100) as u8)
                .unwrap_or_else(|| compute_context_percent(context_tokens, context_window));
            Some(AgentContextSnapshot {
                context_used_percent,
                context_tokens,
                context_window,
                formatted_tokens: if context_tokens > 0 {
                    format_compact_tokens(context_tokens)
                } else {
                    String::new()
                },
                model_label: c
                    .get("model_label")
                    .and_then(JsonValue::as_str)
                    .map(ToString::to_string),
                effort_label: c
                    .get("effort_label")
                    .and_then(JsonValue::as_str)
                    .map(ToString::to_string),
                raw_model: c
                    .get("raw_model")
                    .and_then(JsonValue::as_str)
                    .map(ToString::to_string),
                agent_session_id: root
                    .get("claude_session_id")
                    .and_then(JsonValue::as_str)
                    .map(ToString::to_string),
            })
        });
        let active_subagent_ids = root
            .get("active_subagent_ids")
            .and_then(JsonValue::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(JsonValue::as_str)
                    .take(MAX_TRACKED_CLAUDE_SUBAGENT_IDS)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            seq: root.get("seq").and_then(JsonValue::as_u64).unwrap_or(0),
            lifecycle_seq: root
                .get("lifecycle_seq")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0),
            context_reset_seq: root
                .get("context_reset_seq")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0),
            updated_at_ms: root
                .get("updated_at_ms")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0),
            rate_limits_updated_at_ms: root
                .get("rate_limits_updated_at_ms")
                .and_then(JsonValue::as_u64),
            claude_session_id: root
                .get("claude_session_id")
                .and_then(JsonValue::as_str)
                .filter(|s| is_valid_agy_conversation_uuid(s))
                .map(ToString::to_string),
            transcript_path: root
                .get("transcript_path")
                .and_then(JsonValue::as_str)
                .and_then(sanitize_claude_transcript_path),
            lifecycle_state: root
                .get("lifecycle_state")
                .and_then(JsonValue::as_str)
                .map(ToString::to_string),
            active_subagents: root
                .get("active_subagents")
                .and_then(JsonValue::as_u64)
                .map(|n| n.min(u64::from(u16::MAX)) as u16)
                .unwrap_or(0),
            active_subagent_ids,
            context,
            five_hour_used_percent: root
                .get("five_hour_used_percent")
                .and_then(JsonValue::as_f64)
                .filter(|v| v.is_finite())
                .map(|v| (v as f32).clamp(0.0, 100.0)),
            five_hour_resets_at: root
                .get("five_hour_resets_at")
                .and_then(JsonValue::as_i64),
            seven_day_used_percent: root
                .get("seven_day_used_percent")
                .and_then(JsonValue::as_f64)
                .filter(|v| v.is_finite())
                .map(|v| (v as f32).clamp(0.0, 100.0)),
            seven_day_resets_at: root
                .get("seven_day_resets_at")
                .and_then(JsonValue::as_i64),
        })
    }
}

/// Reads `session-<owo_session_id>.json` from `home_dir` if present, regular, and within size bounds.
pub fn load_claude_hook_telemetry_from_home(
    home_dir: &Path,
    owo_session_id: u64,
) -> Option<ClaudeHookTelemetryState> {
    let path = claude_telemetry_session_path(home_dir, owo_session_id);
    let meta = fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink()
        || !meta.file_type().is_file()
        || meta.len() > MAX_CLAUDE_TELEMETRY_FILE_BYTES
    {
        return None;
    }
    let raw = fs::read_to_string(&path).ok()?;
    ClaudeHookTelemetryState::from_json_str(&raw)
}

/// Atomically saves `state` to `session-<owo_session_id>.json` inside a `0o700` private directory.
pub fn save_claude_hook_telemetry_to_home(
    home_dir: &Path,
    owo_session_id: u64,
    state: &ClaudeHookTelemetryState,
) -> Result<(), CoreError> {
    let dir = home_dir.join(CLAUDE_TELEMETRY_RELATIVE_DIR);
    ensure_private_directory(&dir).map_err(|(ctx, err)| {
        CoreError::backend("create claude telemetry dir", format!("{ctx}: {err}"))
    })?;
    let path = claude_telemetry_session_path(home_dir, owo_session_id);
    if let Ok(meta) = fs::symlink_metadata(&path)
        && (meta.file_type().is_symlink() || !meta.file_type().is_file())
    {
        return Err(CoreError::backend(
            "write claude telemetry",
            "refusing to overwrite symlink or non-regular telemetry file",
        ));
    }
    write_text_file_atomic(&path, &state.to_json_string()).map_err(|(ctx, err)| {
        CoreError::backend("write claude telemetry", format!("{ctx}: {err}"))
    })
}

/// Atomically updates `session-<owo_session_id>.json` under an exclusive advisory file lock
/// (`session-<owo_session_id>.lock`) so concurrent Claude hooks and `statusLine` invocations
/// never race or drop subagent/lifecycle updates (`#484`).
pub fn update_claude_hook_telemetry_in_home(
    home_dir: &Path,
    owo_session_id: u64,
    mutate: impl FnOnce(&mut ClaudeHookTelemetryState) -> bool,
) -> Result<bool, CoreError> {
    let dir = home_dir.join(CLAUDE_TELEMETRY_RELATIVE_DIR);
    ensure_private_directory(&dir).map_err(|(ctx, err)| {
        CoreError::backend("create claude telemetry dir", format!("{ctx}: {err}"))
    })?;
    let lock_path = dir.join(format!("session-{owo_session_id}.lock"));
    if let Ok(meta) = fs::symlink_metadata(&lock_path)
        && (meta.file_type().is_symlink() || !meta.file_type().is_file())
    {
        return Err(CoreError::backend(
            "lock claude telemetry",
            "refusing to open symlink or non-regular lock file",
        ));
    }
    let mut lock_opts = OpenOptions::new();
    lock_opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        lock_opts.mode(0o600);
    }
    let lock_file = lock_opts
        .open(&lock_path)
        .map_err(|err| CoreError::backend("open claude telemetry lock", err.to_string()))?;
    lock_file
        .lock()
        .map_err(|err| CoreError::backend("lock claude telemetry", err.to_string()))?;

    let mut state = load_claude_hook_telemetry_from_home(home_dir, owo_session_id).unwrap_or_default();
    let changed = mutate(&mut state);
    if changed {
        save_claude_hook_telemetry_to_home(home_dir, owo_session_id, &state)?;
    }
    Ok(changed)
}

/// Removes `session-<owo_session_id>.json` and its lock file when a local Session closes.
pub fn remove_claude_hook_telemetry_from_home(home_dir: &Path, owo_session_id: u64) {
    let json_path = claude_telemetry_session_path(home_dir, owo_session_id);
    let lock_path = home_dir
        .join(CLAUDE_TELEMETRY_RELATIVE_DIR)
        .join(format!("session-{owo_session_id}.lock"));
    for path in [json_path, lock_path] {
        if let Err(err) = fs::remove_file(&path)
            && err.kind() != ErrorKind::NotFound
        {
            eprintln!("owo-mux failed to remove {}: {err}", path.display());
        }
    }
}

/// Sweeps stale `session-*.json` and `session-*.lock` files from `CLAUDE_TELEMETRY_RELATIVE_DIR`
/// on startup so recycled `SessionId`s from a previous run never inherit stale telemetry (`#484`).
pub fn clear_claude_hook_telemetry_dir_in_home(home_dir: &Path) {
    let dir = home_dir.join(CLAUDE_TELEMETRY_RELATIVE_DIR);
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with("session-")
            && (name_str.ends_with(".json") || name_str.ends_with(".lock"))
            && entry.file_type().is_ok_and(|ft| ft.is_file())
            && let Err(err) = fs::remove_file(entry.path())
            && err.kind() != ErrorKind::NotFound
        {
            eprintln!("owo-mux failed to sweep stale telemetry {name_str}: {err}");
        }
    }
}

/// Reads the trailing `AGY_TRANSCRIPT_TAIL_BYTES` of an explicit Claude transcript file path
/// reported by Claude Code hooks or `statusLine`, requiring an absolute regular `.jsonl` file
/// and refusing symlinks and non-regular files (FIFOs/devices) (`RULE-027`).
pub fn load_claude_context_from_transcript_path(transcript_path: &str) -> Option<AgentContextSnapshot> {
    let path = Path::new(transcript_path);
    if !path.is_absolute() || path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
        return None;
    }
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    let mut open_opts = OpenOptions::new();
    open_opts.read(true);
    #[cfg(target_os = "macos")]
    open_opts.custom_flags(MACOS_O_NOFOLLOW | MACOS_O_NONBLOCK);
    let mut file = open_opts.open(path).ok()?;
    let file_meta = file.metadata().ok()?;
    if !file_meta.file_type().is_file() {
        return None;
    }
    let len = file_meta.len();
    let mut window = AGY_TRANSCRIPT_TAIL_BYTES;
    loop {
        let max_bytes = window as u64;
        let seek_pos = len.saturating_sub(max_bytes);
        file.seek(SeekFrom::Start(seek_pos)).ok()?;
        let mut buf = Vec::with_capacity(len.min(max_bytes) as usize);
        (&file).take(max_bytes).read_to_end(&mut buf).ok()?;
        let tail = String::from_utf8_lossy(&buf);
        if let Some(parsed) = parse_claude_transcript_tail(&tail) {
            return Some(parsed);
        }
        if len <= max_bytes || window >= TRANSCRIPT_MAX_TAIL_BYTES {
            return None;
        }
        window = window.saturating_mul(4).min(TRANSCRIPT_MAX_TAIL_BYTES);
    }
}

/// Encodes a POSIX workspace path into Claude Code's `~/.claude/projects/<encoded-cwd>` directory slug.
fn encode_claude_project_dir_candidates(path: &str) -> [String; 2] {
    let all_non_alnum: String = path
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let slashes_only = path.replace('/', "-");
    [all_non_alnum, slashes_only]
}

/// Existing Claude Code project directories under `home_dir/.claude/projects/` for `cwd`, matching both literal
/// and canonicalized `cwd`; `None` when `cwd` is empty or the projects root is missing.
fn claude_project_dirs(home_dir: &Path, cwd: &str) -> Option<Vec<PathBuf>> {
    let normalized_cwd = normalize_workspace_path_key(cwd);
    if normalized_cwd.is_empty() {
        return None;
    }
    let canonical_cwd = fs::canonicalize(normalized_cwd)
        .ok()
        .and_then(|path| path.to_str().map(ToString::to_string));
    let projects_root = home_dir.join(CLAUDE_PROJECTS_RELATIVE_PATH);
    if !projects_root.is_dir() {
        return None;
    }

    let mut project_dirs = Vec::new();
    for raw_path in [
        Some(normalized_cwd),
        canonical_cwd.as_deref().map(normalize_workspace_path_key),
    ]
    .into_iter()
    .flatten()
    {
        for encoded in encode_claude_project_dir_candidates(raw_path) {
            let candidate = projects_root.join(encoded);
            if candidate.is_dir() && !project_dirs.contains(&candidate) {
                project_dirs.push(candidate);
            }
        }
    }
    Some(project_dirs)
}

/// Reads the trailing `max_bytes` of the Claude Code transcript `<session_id>.jsonl` a pane is bound to by
/// `--session-id` (#341), for Copy as Markdown's source lookup. `None` for an invalid id or a missing transcript.
pub fn load_claude_transcript_tail_from_home(
    home_dir: &Path,
    cwd: &str,
    session_id: &str,
    max_bytes: usize,
) -> Option<String> {
    if !is_valid_agy_conversation_uuid(session_id) {
        return None;
    }
    claude_project_dirs(home_dir, cwd)?
        .iter()
        .find_map(|dir| read_file_tail_bounded(&dir.join(format!("{session_id}.jsonl")), max_bytes))
}

/// Reads the trailing `AGY_TRANSCRIPT_TAIL_BYTES` of the Claude Code JSONL transcript under
/// `home_dir/.claude/projects/<encoded-cwd>/`, matching both literal and canonicalized `cwd`. A pane bound by
/// `--session-id` reads only `<session_id>.jsonl`; unbound (adopted or external) panes read the newest transcript.
pub fn load_claude_session_context_from_home(
    home_dir: &Path,
    cwd: &str,
    session_id: Option<&str>,
) -> Option<AgentContextSnapshot> {
    let project_dirs = claude_project_dirs(home_dir, cwd)?;

    // shortcut: `/clear` or an in-app `/resume` moves Claude to a new transcript while argv keeps the launch id, so
    // the pane shows the old one until relaunch; upgrade by reading `session_id` from the #340 statusline payload.
    if let Some(id) = session_id.filter(|id| is_valid_agy_conversation_uuid(id)) {
        return project_dirs.iter().find_map(|dir| {
            parse_file_tail_stepped(
                &dir.join(format!("{id}.jsonl")),
                parse_claude_transcript_tail,
            )
            .map(|mut parsed| {
                parsed.agent_session_id = Some(id.to_string());
                parsed
            })
        });
    }

    let mut jsonl_files: Vec<(Option<SystemTime>, PathBuf)> = Vec::new();
    for dir in project_dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl")
                && entry.file_type().is_ok_and(|ft| ft.is_file())
            {
                let mtime = entry.metadata().ok().and_then(|m| m.modified().ok());
                jsonl_files.push((mtime, path));
            }
        }
    }
    jsonl_files.sort_by_key(|a| std::cmp::Reverse(a.0));

    for (_, path) in jsonl_files.into_iter().take(4) {
        if let Some(mut parsed) = parse_file_tail_stepped(&path, parse_claude_transcript_tail) {
            if let Some(stem) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| is_valid_agy_conversation_uuid(s))
            {
                parsed.agent_session_id = Some(stem.to_string());
            }
            return Some(parsed);
        }
    }
    None
}

/// Parses a Gemini CLI chat JSON document for the last model turn's numeric prompt token count
/// (`tokens.input` or `usageMetadata.promptTokenCount`) and `model`. Gemini CLI logs carry no window,
/// so `context_window` is `0` (unknown) and the status bar shows `ctx --` with the token count.
pub fn parse_gemini_cli_chat_usage(json_text: &str) -> Option<AgentContextSnapshot> {
    let trimmed = json_text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let root = parse_json(trimmed).ok()?;
    let root_model = root
        .get("model")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty());

    let messages = root
        .get("messages")
        .or_else(|| root.get("history"))
        .and_then(JsonValue::as_array)?;

    for message in messages.iter().rev() {
        let tokens_input = message
            .get("tokens")
            .and_then(|toks| {
                toks.get("input")
                    .or_else(|| toks.get("promptTokenCount"))
                    .and_then(JsonValue::as_u64)
            })
            .or_else(|| {
                message
                    .get("usageMetadata")
                    .or_else(|| message.get("usage_metadata"))
                    .and_then(|meta| {
                        meta.get("promptTokenCount")
                            .or_else(|| meta.get("prompt_token_count"))
                            .and_then(JsonValue::as_u64)
                    })
            })
            .or_else(|| message.get("promptTokenCount").and_then(JsonValue::as_u64));
        let Some(context_tokens) = tokens_input else {
            continue;
        };
        let raw_model = message
            .get("model")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .or(root_model);
        let context_window = 0;
        let (model_label, effort_label) =
            match raw_model.and_then(split_agent_model_label_and_effort) {
                Some((label, eff)) => (Some(label), eff),
                None => (None, None),
            };
        return Some(AgentContextSnapshot {
            context_used_percent: compute_context_percent(context_tokens, context_window),
            context_tokens,
            context_window,
            formatted_tokens: format_compact_tokens(context_tokens),
            model_label,
            effort_label,
            raw_model: raw_model.map(ToString::to_string),
            agent_session_id: None,
        });
    }
    None
}

/// Computes lowercase SHA-256 hex digest (FIPS 180-4) for matching Gemini CLI `~/.gemini/tmp/<hash>` directories without external dependencies.
fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(input.len() + 72);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (idx, word) in w.iter_mut().take(16).enumerate() {
            let base = idx * 4;
            *word = u32::from_be_bytes([
                chunk[base],
                chunk[base + 1],
                chunk[base + 2],
                chunk[base + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

/// Reads the newest bounded Gemini CLI chat JSON file under `home_dir/.gemini/tmp/*/chats/*.json`
/// matching `cwd` (via `.project_root` or SHA-256 project hash, symlink-safe).
pub fn load_gemini_cli_session_context_from_home(
    home_dir: &Path,
    cwd: &str,
) -> Option<AgentContextSnapshot> {
    let normalized_cwd = normalize_workspace_path_key(cwd);
    if normalized_cwd.is_empty() {
        return None;
    }
    let canonical_cwd = fs::canonicalize(normalized_cwd)
        .ok()
        .and_then(|path| path.to_str().map(ToString::to_string));
    let canonical_norm = canonical_cwd.as_deref().map(normalize_workspace_path_key);
    let tmp_root = home_dir.join(GEMINI_TMP_RELATIVE_PATH);
    if !tmp_root.is_dir() {
        return None;
    }

    let mut target_hashes = HashSet::new();
    target_hashes.insert(sha256_hex(normalized_cwd.as_bytes()));
    if let Some(canon) = canonical_norm {
        target_hashes.insert(sha256_hex(canon.as_bytes()));
    }

    let mut chat_dirs = Vec::new();
    let Ok(entries) = fs::read_dir(&tmp_root) else {
        return None;
    };
    for entry in entries.flatten() {
        let dir_path = entry.path();
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let chats_dir = dir_path.join("chats");
        if !chats_dir.is_dir() {
            continue;
        }
        let hash_match = entry
            .file_name()
            .to_str()
            .is_some_and(|name| target_hashes.contains(name));
        let root_match = if hash_match {
            true
        } else {
            fs::read_to_string(dir_path.join(".project_root"))
                .ok()
                .is_some_and(|root_raw| {
                    workspace_paths_match(&root_raw, normalized_cwd, canonical_norm)
                })
        };
        if root_match {
            chat_dirs.push(chats_dir);
        }
    }

    let mut chat_files: Vec<(Option<SystemTime>, PathBuf)> = Vec::new();
    for chats_dir in chat_dirs {
        let Ok(entries) = fs::read_dir(chats_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("json")
                && entry.file_type().is_ok_and(|ft| ft.is_file())
                && let Ok(meta) = entry.metadata()
                && meta.len() <= MAX_GEMINI_CHAT_FILE_BYTES
            {
                chat_files.push((meta.modified().ok(), path));
            }
        }
    }
    chat_files.sort_by_key(|a| std::cmp::Reverse(a.0));

    for (_, path) in chat_files.into_iter().take(4) {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file
            .take(MAX_GEMINI_CHAT_FILE_BYTES.saturating_add(1))
            .read_to_end(&mut bytes)
            .is_err()
            || (bytes.len() as u64) > MAX_GEMINI_CHAT_FILE_BYTES
        {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        if let Some(parsed) = parse_gemini_cli_chat_usage(&text) {
            return Some(parsed);
        }
    }
    None
}

/// Returns `true` when `lower` starts with `prefix` and the following byte (if any) is not an ASCII digit.
fn matches_model_version_prefix(lower: &str, prefix: &str) -> bool {
    lower
        .strip_prefix(prefix)
        .is_some_and(|rest| !rest.as_bytes().first().is_some_and(u8::is_ascii_digit))
}

/// Maps a known Grok Build model identifier to its context window in tokens (`0` when unknown) (`#486`).
///
/// Known windows: `grok-4.3` / `grok-4.20` -> `1_000_000`, `grok-4.5` / `grok-4.6` / `grok-4.7` -> `500_000`,
/// `grok-build-0.1` -> `256_000`.
pub fn grok_context_window_for_model(model: Option<&str>) -> u64 {
    let Some(raw) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return 0;
    };
    let lower = raw.to_ascii_lowercase();
    if ["grok-4.3", "grok-4-3", "grok-4.20", "grok-4-20"]
        .iter()
        .any(|prefix| matches_model_version_prefix(&lower, prefix))
    {
        return GROK_CONTEXT_WINDOW_1M;
    }
    if [
        "grok-4.5", "grok-4-5", "grok-4.6", "grok-4-6", "grok-4.7", "grok-4-7",
    ]
    .iter()
    .any(|prefix| matches_model_version_prefix(&lower, prefix))
    {
        return GROK_CONTEXT_WINDOW_500K;
    }
    if ["grok-build-0.1", "grok-build-0-1"]
        .iter()
        .any(|prefix| matches_model_version_prefix(&lower, prefix))
    {
        return GROK_CONTEXT_WINDOW_256K;
    }
    0
}

/// Extracts `current_model_id` (or `model_id` / `model`) from a Grok Build `summary.json` document.
fn parse_grok_summary_model(summary_json: &str) -> Option<String> {
    let root = parse_json(summary_json).ok()?;
    for key in ["current_model_id", "model_id", "model"] {
        if let Some(model) = root
            .get(key)
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            return Some(model.to_string());
        }
    }
    None
}

/// Extracts `(context_tokens, optional_model)` from a single Grok Build `turn_completed` JSON object.
fn extract_grok_turn_usage(root: &JsonValue) -> Option<(u64, Option<String>)> {
    let candidate = root
        .get("params")
        .and_then(|params| params.get("update"))
        .or_else(|| root.get("update"))
        .unwrap_or(root);
    let event_kind = candidate
        .get("sessionUpdate")
        .or_else(|| candidate.get("type"))
        .and_then(JsonValue::as_str)?;
    if event_kind != "turn_completed" {
        return None;
    }
    let usage = candidate.get("usage")?;
    let prompt_tokens = usage
        .get("promptTokens")
        .or_else(|| usage.get("prompt_tokens"))
        .and_then(JsonValue::as_u64);
    let total_tokens = usage
        .get("totalTokens")
        .or_else(|| usage.get("total_tokens"))
        .and_then(JsonValue::as_u64);
    let cache_read = usage
        .get("cacheReadTokens")
        .or_else(|| usage.get("cache_read_tokens"))
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);
    let cache_write = usage
        .get("cacheWriteTokens")
        .or_else(|| usage.get("cache_write_tokens"))
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);

    let context_tokens = match prompt_tokens {
        Some(tokens) if tokens > 0 => tokens,
        _ if cache_read > 0 || cache_write > 0 => cache_read.saturating_add(cache_write),
        _ => total_tokens?,
    };
    let model = candidate
        .get("model")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(ToString::to_string);
    Some((context_tokens, model))
}

/// Builds an `AgentContextSnapshot` from Grok Build `context_tokens` and optional `raw_model`.
fn build_grok_context_snapshot(
    context_tokens: u64,
    raw_model: Option<String>,
) -> AgentContextSnapshot {
    let context_window = grok_context_window_for_model(raw_model.as_deref());
    let (model_label, effort_label) = match raw_model
        .as_deref()
        .and_then(split_agent_model_label_and_effort)
    {
        Some((label, eff)) => (Some(label), eff),
        None => (None, None),
    };
    AgentContextSnapshot {
        context_used_percent: compute_context_percent(context_tokens, context_window),
        context_tokens,
        context_window,
        formatted_tokens: format_compact_tokens(context_tokens),
        model_label,
        effort_label,
        raw_model,
        agent_session_id: None,
    }
}

/// Parses Grok Build `summary.json` (optional) and trailing `updates.jsonl` lines for the latest
/// `turn_completed` usage and model metadata (`#486`).
pub fn parse_grok_session_files(
    summary_json: Option<&str>,
    updates_jsonl_tail: &str,
) -> Option<AgentContextSnapshot> {
    let summary_model = summary_json.and_then(parse_grok_summary_model);
    for line in updates_jsonl_tail.lines().rev() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(root) = parse_json(trimmed) else {
            continue;
        };
        if let Some((context_tokens, turn_model)) = extract_grok_turn_usage(&root) {
            let effective_model = turn_model.or(summary_model);
            return Some(build_grok_context_snapshot(context_tokens, effective_model));
        }
    }
    None
}

/// Parses the compact JSON payload emitted by `remote_grok_context_shell_snippet` under `===GROK_CONTEXT===`.
fn parse_grok_remote_context(raw: &str) -> Option<AgentContextSnapshot> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let root = parse_json(trimmed).ok()?;
    let summary_model = root
        .get("current_model_id")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(ToString::to_string);
    let turn = root.get("turn")?;
    let (context_tokens, turn_model) = extract_grok_turn_usage(turn)?;
    Some(build_grok_context_snapshot(
        context_tokens,
        turn_model.or(summary_model),
    ))
}

/// Reads the newest Grok Build session under `$GROK_HOME/sessions/<url-encoded-cwd>/<uuid>/`
/// (default `home_dir/.grok/sessions/`) matching `cwd` (symlink-safe, bounded reads) (`#486`).
pub fn load_grok_session_context_from_home(
    home_dir: &Path,
    grok_home_env: Option<&str>,
    cwd: &str,
) -> Option<AgentContextSnapshot> {
    let normalized_cwd = normalize_workspace_path_key(cwd);
    if normalized_cwd.is_empty() {
        return None;
    }
    let canonical_cwd = fs::canonicalize(normalized_cwd)
        .ok()
        .and_then(|path| path.to_str().map(ToString::to_string));
    let canonical_norm = canonical_cwd.as_deref().map(normalize_workspace_path_key);
    let sessions_root = crate::agents::resolve_grok_home_dir(home_dir, grok_home_env).join("sessions");
    if !sessions_root.is_dir() {
        return None;
    }

    let Ok(ws_entries) = fs::read_dir(&sessions_root) else {
        return None;
    };
    let mut session_dirs: Vec<(Option<SystemTime>, PathBuf)> = Vec::new();
    for ws_entry in ws_entries.flatten() {
        if !ws_entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let Some(encoded_name) = ws_entry.file_name().to_str().map(ToString::to_string) else {
            continue;
        };
        let decoded = crate::artifacts::percent_decode_path(&encoded_name, &encoded_name)
            .unwrap_or(encoded_name);
        if !workspace_paths_match(&decoded, normalized_cwd, canonical_norm) {
            continue;
        }
        let Ok(uuid_entries) = fs::read_dir(ws_entry.path()) else {
            continue;
        };
        for uuid_entry in uuid_entries.flatten() {
            if !uuid_entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                continue;
            }
            let session_dir = uuid_entry.path();
            let updates_mtime = fs::metadata(session_dir.join("updates.jsonl"))
                .ok()
                .and_then(|m| m.modified().ok());
            let summary_mtime = fs::metadata(session_dir.join("summary.json"))
                .ok()
                .and_then(|m| m.modified().ok());
            let newest = match (updates_mtime, summary_mtime) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            if newest.is_some() {
                session_dirs.push((newest, session_dir));
            }
        }
    }
    session_dirs.sort_by_key(|a| std::cmp::Reverse(a.0));

    for (_, session_dir) in session_dirs.into_iter().take(4) {
        let summary_text = File::open(session_dir.join("summary.json"))
            .ok()
            .and_then(|file| {
                let mut bytes = Vec::new();
                file.take(MAX_GROK_SUMMARY_FILE_BYTES.saturating_add(1))
                    .read_to_end(&mut bytes)
                    .ok()?;
                ((bytes.len() as u64) <= MAX_GROK_SUMMARY_FILE_BYTES)
                    .then(|| String::from_utf8_lossy(&bytes).into_owned())
            });
        let Some(updates_tail) =
            read_file_tail_bounded(&session_dir.join("updates.jsonl"), AGY_TRANSCRIPT_TAIL_BYTES)
        else {
            continue;
        };
        if let Some(parsed) = parse_grok_session_files(summary_text.as_deref(), &updates_tail) {
            return Some(parsed);
        }
    }
    None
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
