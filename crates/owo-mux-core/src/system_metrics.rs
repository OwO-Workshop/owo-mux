use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::domain::{HostId, SessionTelemetry};
use crate::error::CoreError;
use crate::settings::StatusBarSettings;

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
/// Sentinel emitted in the remote `===USAGE===` section when neither cache path exists.
const REMOTE_USAGE_MISSING_SENTINEL: &str = "__OWO_MUX_USAGE_MISSING__";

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

/// Parsed 6-field agent plan usage cache entry written by the statusline hook.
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

/// Returns the ordered `[primary, fallback]` usage cache paths under `home_dir`.
pub fn usage_cache_candidate_paths(home_dir: &Path) -> [PathBuf; 2] {
    [
        home_dir.join(PRIMARY_USAGE_CACHE_RELATIVE_PATH),
        home_dir.join(FALLBACK_USAGE_CACHE_RELATIVE_PATH),
    ]
}

/// Parses a 6-field tab-separated agent usage cache row (`epoch\t5h%\t5h_reset\t7d%\t7d_reset\tpace`).
///
/// Returns `None` when fewer than 6 tab-separated fields exist, numeric fields fail to parse,
/// or percentage values are non-finite.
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
        five_hour_reset: fields[2].trim().to_string(),
        seven_day_percent: seven_day_percent.clamp(0.0, 100.0),
        seven_day_reset: fields[4].trim().to_string(),
        pace_percent,
    })
}

/// Reads and parses the agent usage cache under `home_dir`, checking primary before fallback (`PROG-074`).
pub fn load_usage_cache_from_home(home_dir: &Path) -> UsageCacheState {
    let mut saw_existing_file = false;
    for path in usage_cache_candidate_paths(home_dir) {
        match fs::read_to_string(&path) {
            Ok(contents) => {
                saw_existing_file = true;
                if let Some(parsed) = parse_usage_tsv(&contents) {
                    return UsageCacheState::Available(parsed);
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => {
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
    /// Active Session context window utilization (`ctx 27%` or dim `ctx --`).
    ContextWindow,
    /// Running subagent count (`⚡2`, omitted when `None` or `0`).
    Subagents,
    /// Five-hour plan quota and optional condensed reset countdown (`5h 32% (3h)`).
    FiveHourQuota,
    /// Seven-day plan quota and optional condensed reset countdown (`7d 5% (6d)`).
    SevenDayQuota,
    /// Signed 7-day burn-rate pace delta (`pace +4%`).
    Pace,
    /// Dim `(stale)` indicator shown when the cached usage row is older than 5 minutes.
    StaleIndicator,
    /// Dim `plan n/a` fallback shown when plan segments are enabled but no usage cache is readable.
    PlanUnavailable,
}

/// Single rendered telemetry or plan-quota segment inside `StatusBarView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBarSegment {
    /// Segment category for tests and tooltips.
    pub kind: StatusBarSegmentKind,
    /// Leading muted label (for example `"ctx"`, `"5h"`, `"7d"`, `"pace"`), empty for icon/badge segments.
    pub prefix: String,
    /// Primary colored value text (for example `"27%"`, `"⚡2"`, `"32%"`, `"+4%"`, `"(stale)"`).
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

/// Right-hand clickable System Monitor / Keep Alive summary pill projected onto the Bottom Status Bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBarSystemPill {
    /// Compact pill text (`"☕ On"` when enabled, `"☕ Off"` when Keep Alive is off).
    pub label: String,
    /// Hover tooltip describing the click action (`⌘S`) and active Host context.
    pub tooltip: String,
    /// Semantic accent tone (`Green` when Keep Alive is active, `Dim` when off).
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
}

/// Complete pure-Rust view model for one frame of the Bottom Status Bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBarView {
    /// Left-hand ordered telemetry and plan-quota segments joined by ` · `.
    pub segments: Vec<StatusBarSegment>,
    /// Optional right-hand clickable System Monitor / Keep Alive pill.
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
    if !input.settings.visible {
        return None;
    }

    let mut segments = Vec::new();

    if input.settings.show_context_window {
        match input.telemetry.context_used_percent {
            Some(raw_pct) => {
                let pct = raw_pct.min(100);
                segments.push(StatusBarSegment {
                    kind: StatusBarSegmentKind::ContextWindow,
                    prefix: "ctx".to_string(),
                    value: format!("{pct}%"),
                    suffix: None,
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
            value: format!("\u{26a1}{count}"),
            suffix: None,
            tone: StatusBarTone::Neutral,
        });
    }

    if input.settings.needs_usage_cache() {
        match input.usage {
            UsageCacheState::Available(usage) => {
                if input.settings.show_5h_quota {
                    let pct = normalize_plan_percent(usage.five_hour_percent);
                    segments.push(StatusBarSegment {
                        kind: StatusBarSegmentKind::FiveHourQuota,
                        prefix: "5h".to_string(),
                        value: format!("{pct}%"),
                        suffix: format_plan_reset_suffix(&usage.five_hour_reset),
                        tone: classify_status_bar_plan_tone(usage.five_hour_percent),
                    });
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
        let host_suffix = input
            .active_host_label
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(|label| format!(" · {label}"))
            .unwrap_or_default();
        if input.keep_alive_enabled {
            StatusBarSystemPill {
                label: "\u{2615} On".to_string(),
                tooltip: format!("System Monitor (\u{2318}S) · Keep Alive On{host_suffix}"),
                tone: StatusBarTone::Green,
            }
        } else {
            StatusBarSystemPill {
                label: "\u{2615} Off".to_string(),
                tooltip: format!("System Monitor (\u{2318}S) · Keep Alive Off{host_suffix}"),
                tone: StatusBarTone::Dim,
            }
        }
    });

    Some(StatusBarView {
        segments,
        system_pill,
    })
}

/// Shared POSIX shell fragment emitting `===USAGE===` from primary or fallback usage cache paths (`RULE-027`).
fn remote_usage_cache_shell_snippet() -> String {
    format!(
        "echo '{REMOTE_METRICS_SECTION_USAGE}'; \
        if [ -s \"$HOME/{PRIMARY_USAGE_CACHE_RELATIVE_PATH}\" ]; then \
            cat \"$HOME/{PRIMARY_USAGE_CACHE_RELATIVE_PATH}\" 2>/dev/null; \
        elif [ -s \"$HOME/{FALLBACK_USAGE_CACHE_RELATIVE_PATH}\" ]; then \
            cat \"$HOME/{FALLBACK_USAGE_CACHE_RELATIVE_PATH}\" 2>/dev/null; \
        elif [ -e \"$HOME/{PRIMARY_USAGE_CACHE_RELATIVE_PATH}\" ] || [ -e \"$HOME/{FALLBACK_USAGE_CACHE_RELATIVE_PATH}\" ]; then \
            true; \
        else \
            echo '{REMOTE_USAGE_MISSING_SENTINEL}'; \
        fi"
    )
}

/// Builds a minimal POSIX shell script executed over SSH to read only remote wall-clock epoch and `usage.txt`.
pub fn build_remote_usage_cache_script() -> String {
    format!(
        "echo '{REMOTE_METRICS_SECTION_EPOCH}'; date +%s 2>/dev/null; {}",
        remote_usage_cache_shell_snippet()
    )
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

/// Parses the lightweight `build_remote_usage_cache_script` output into `(UsageCacheState, epoch_secs)`.
pub fn parse_collected_usage_output(
    raw: &str,
    fallback_epoch_secs: i64,
) -> (UsageCacheState, i64) {
    let sections = split_delimited_sections(raw);
    let epoch_secs = sections
        .get(REMOTE_METRICS_SECTION_EPOCH)
        .and_then(|body| body.trim().parse::<i64>().ok())
        .unwrap_or(fallback_epoch_secs);
    let state = parse_usage_cache_section(&sections);
    (state, epoch_secs)
}

/// Builds the batched POSIX shell script executed over SSH to collect all System Monitor metrics in one round trip.
///
/// When `include_cpu_delta` is `true`, emits two per-core tick samples separated by
/// `SYSTEM_MONITOR_INITIAL_CPU_SAMPLE_MS` so the first render on a newly selected Host displays
/// immediate per-core CPU percentages. Falls back to `top -l 1` on Darwin only when Mach ticks are unavailable.
pub fn build_remote_metrics_collection_script(include_cpu_delta: bool) -> String {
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
        {usage_snippet}",
        usage_snippet = remote_usage_cache_shell_snippet()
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
