//! Shared timing, percentile, sample-recording, and default terminal geometry helpers for OwO Mux benchmarks.
//!
//! Every bench calls `init()` first and `record()` once per metric. `record()` enforces
//! `MIN_SAMPLES`, prints p50/p95/p99 plus MAD, and appends one JSON line per metric (with the
//! macOS thermal state at record time) to `$OWO_BENCH_JSON` for `scripts/bench.sh`. `OWO_BENCH_FILTER` (comma-separated substrings)
//! limits which metric ids run via `selected()`.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::error::Error;
use std::io::Write;

use owo_mux_app::{ThreadQosClass, set_current_thread_qos};
use owo_mux_core::JsonValue;

/// Default terminal grid width in columns for standard viewport benchmarks.
pub const DEFAULT_TERMINAL_COLS: u16 = 120;
/// Default terminal grid height in rows for standard viewport benchmarks.
pub const DEFAULT_TERMINAL_ROWS: u16 = 40;
/// Default monospace cell width in pixels.
pub const DEFAULT_CELL_WIDTH_PX: u32 = 8;
/// Default monospace cell height in pixels.
pub const DEFAULT_CELL_HEIGHT_PX: u32 = 19;
/// Number of bytes per kibibyte (`1024`).
pub const BYTES_PER_KIB_USIZE: usize = 1024;
/// Number of bytes per kibibyte as `f64` for throughput/latency conversions.
pub const BYTES_PER_KIB: f64 = 1024.0;
/// Number of bytes per mebibyte (`1024 * 1024`) as `f64`.
pub const BYTES_PER_MIB: f64 = (1024 * 1024) as f64;
/// Milliseconds per second.
pub const MS_PER_SEC: f64 = 1_000.0;
/// Microseconds per second.
pub const US_PER_SEC: f64 = 1_000_000.0;
/// Nanoseconds per second.
pub const NS_PER_SEC: f64 = 1_000_000_000.0;
/// Nanoseconds per second as `u128` for integer interval calculations.
pub const NS_PER_SEC_U128: u128 = 1_000_000_000;
/// Nanoseconds per microsecond.
pub const NS_PER_US: f64 = 1_000.0;
/// Scrubbed real agent byte captures under `benches/fixtures/` (recorded with tmux `pipe-pane`, #373).
pub const AGENT_CAPTURES: [&str; 4] =
    ["claude_reply", "claude_redraw", "agy_session", "agy_redraw"];

/// Bytes fed per frame when replaying a capture; `pipe-pane` keeps no write boundaries, so frames are fixed slices.
pub const CAPTURE_FRAME_BYTES: usize = 512;

/// Reads the `benches/fixtures/<name>.vt` capture.
pub fn load_capture(name: &str) -> std::io::Result<Vec<u8>> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("benches/fixtures")
        .join(format!("{name}.vt"));
    std::fs::read(&path)
        .map_err(|err| std::io::Error::new(err.kind(), format!("{}: {err}", path.display())))
}

/// Percent denominator used for nearest-rank percentile indexing.
const PERCENT_DENOM: usize = 100;
/// Minimum timed samples every recorded metric must collect.
pub const MIN_SAMPLES: usize = 100;
/// Default unmeasured warmup passes executed before timing begins.
pub const WARMUP_ITERS: usize = 10;
/// Env var naming the JSON-lines file `record()` appends to (set by `scripts/bench.sh`).
const JSON_ENV: &str = "OWO_BENCH_JSON";
/// Env var holding comma-separated metric id substrings that `selected()` lets through.
const FILTER_ENV: &str = "OWO_BENCH_FILTER";

/// Computes the nearest-rank percentile (`pct` in `0..=100`) from `values`.
pub fn percentile_f64(values: &[f64], pct: usize) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    nearest_rank(&sorted, pct)
}

/// Nearest-rank percentile of an already ascending, non-empty `sorted` slice.
fn nearest_rank(sorted: &[f64], pct: usize) -> f64 {
    // Saturate product so extreme lengths cannot overflow before rounding up.
    let rank = (sorted.len().saturating_mul(pct)).div_ceil(PERCENT_DENOM);
    // Clamp rank-1 at 0 when pct == 0 and at len-1 when pct >= 100.
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

/// Distribution summary of one metric's timed samples.
pub struct Stats {
    /// Number of timed samples.
    pub n: usize,
    /// Median.
    pub p50: f64,
    /// 95th percentile.
    pub p95: f64,
    /// 99th percentile.
    pub p99: f64,
    /// Fastest sample.
    pub min: f64,
    /// Slowest sample.
    pub max: f64,
    /// Median absolute deviation from `p50`, the spread measure.
    pub mad: f64,
}

impl Stats {
    /// Summarizes non-empty `samples`.
    fn from_samples(samples: &[f64]) -> Self {
        debug_assert!(!samples.is_empty(), "Stats::from_samples needs samples");
        let mut sorted = samples.to_vec();
        sorted.sort_by(f64::total_cmp);
        let p50 = nearest_rank(&sorted, 50);
        let mut deviations: Vec<f64> = sorted.iter().map(|v| (v - p50).abs()).collect();
        deviations.sort_by(f64::total_cmp);
        Self {
            n: sorted.len(),
            p50,
            p95: nearest_rank(&sorted, 95),
            p99: nearest_rank(&sorted, 99),
            min: sorted[0],
            max: sorted[sorted.len() - 1],
            mad: nearest_rank(&deviations, 50),
        }
    }
}

/// Pins the bench thread to user-interactive QoS so macOS keeps it on Performance cores.
pub fn init() -> Result<(), Box<dyn Error>> {
    set_current_thread_qos(ThreadQosClass::UserInteractive)
        .map_err(|err| format!("pin bench thread to user-interactive QoS: {err}"))?;
    Ok(())
}

/// `ProcessInfo.thermalState` as `nominal`, `fair`, `serious` or `critical`; `serious` and up means throttled.
#[cfg(target_os = "macos")]
fn thermal_state() -> &'static str {
    use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState};
    match NSProcessInfo::processInfo().thermalState() {
        NSProcessInfoThermalState::Nominal => "nominal",
        NSProcessInfoThermalState::Fair => "fair",
        NSProcessInfoThermalState::Serious => "serious",
        NSProcessInfoThermalState::Critical => "critical",
        _ => "unknown",
    }
}

/// Thermal state is only exposed on macOS.
#[cfg(not(target_os = "macos"))]
fn thermal_state() -> &'static str {
    "unknown"
}

/// Returns whether metric `id` passes `OWO_BENCH_FILTER` (unset or empty lets everything through).
pub fn selected(id: &str) -> bool {
    match std::env::var(FILTER_ENV) {
        Ok(filter) if !filter.trim().is_empty() => filter
            .split(',')
            .map(str::trim)
            .any(|part| !part.is_empty() && id.contains(part)),
        _ => true,
    }
}

/// Prints `id`'s p50/p95/p99/MAD and appends it as one JSON line to `$OWO_BENCH_JSON` when set.
///
/// `id` is `<bench>/<metric...>`; lower is better for every recorded `unit`.
/// Fails when fewer than `MIN_SAMPLES` samples were collected.
pub fn record(id: &str, unit: &str, samples: &[f64]) -> Result<(), Box<dyn Error>> {
    if samples.len() < MIN_SAMPLES {
        return Err(format!(
            "{id}: {} samples collected, at least {MIN_SAMPLES} required",
            samples.len()
        )
        .into());
    }
    let stats = Stats::from_samples(samples);
    println!(
        "  stats {id}: n={} p50={:.3} p95={:.3} p99={:.3} mad={:.3} {unit}",
        stats.n, stats.p50, stats.p95, stats.p99, stats.mad
    );
    let Ok(path) = std::env::var(JSON_ENV) else {
        return Ok(());
    };
    let fields = [
        ("p50", stats.p50),
        ("p95", stats.p95),
        ("p99", stats.p99),
        ("min", stats.min),
        ("max", stats.max),
        ("mad", stats.mad),
    ];
    let mut line: BTreeMap<String, JsonValue> = fields
        .into_iter()
        .map(|(key, value)| (key.to_owned(), JsonValue::Float(value)))
        .collect();
    line.insert("id".into(), JsonValue::String(id.to_owned()));
    line.insert("unit".into(), JsonValue::String(unit.to_owned()));
    line.insert(
        "thermal_state".into(),
        JsonValue::String(thermal_state().into()),
    );
    line.insert(
        "samples".into(),
        JsonValue::Integer(i64::try_from(stats.n).unwrap_or(i64::MAX)),
    );
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|err| format!("open {JSON_ENV}={path}: {err}"))?;
    writeln!(file, "{}", JsonValue::Object(line).to_json_string())
        .map_err(|err| format!("append to {path}: {err}"))?;
    Ok(())
}
