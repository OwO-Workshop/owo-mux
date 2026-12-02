//! Shared timing, percentile, and default terminal geometry helpers for Code Buddy benchmarks.

#![allow(dead_code)]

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
/// Percent denominator used for nearest-rank percentile indexing.
const PERCENT_DENOM: usize = 100;

/// Computes the nearest-rank percentile (`pct` in `0..=100`) from `values`.
pub fn percentile_f64(values: &[f64], pct: usize) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    // Saturate product so extreme lengths cannot overflow before rounding up.
    let rank = (sorted.len().saturating_mul(pct)).div_ceil(PERCENT_DENOM);
    // Clamp rank-1 at 0 when pct == 0 and at len-1 when pct >= 100.
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}
