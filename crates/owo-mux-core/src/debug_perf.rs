use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::{Duration, Instant};

use crate::ambient::{
    AMBIENT_FRAME_HEIGHT, AMBIENT_FRAME_WIDTH, AmbientPreset, render_ambient_frame,
};
use crate::artifact_discovery::ArtifactStreamScanner;
use crate::domain::{HostId, SessionId, SessionStatus, SessionTelemetry};
use crate::json::JsonValue;
use crate::palette::{
    DEFAULT_MAX_PALETTE_RESULTS, PaletteCategory, PaletteItem, PaletteItemKind, rank_palette_items,
};
use crate::settings::{StatusBarSettings, debug_overlay_next_deadline_ms};
use crate::system_metrics::{
    CpuMetrics, MemoryMetrics, StatusBarInput, StorageVolume, SystemMetricsSnapshot,
    UsageCacheState, project_status_bar,
};
use crate::terminal::TerminalBackend;

/// Fixed rolling frame capacity of `FrameTimingRingBuffer` (120 frames = 1 s at 120 Hz / 2 s at 60 Hz).
pub const DEBUG_FRAME_RING_CAPACITY: usize = 120;
/// Default number of recent frame bars rendered in the Minecraft F3-style frame-time graph.
pub const DEBUG_HUD_BAR_COUNT: usize = 56;
/// Live HUD refresh interval in milliseconds (4 Hz) used strictly while `debug_mode && hud_open && window_is_active`.
pub const DEBUG_HUD_REFRESH_INTERVAL_MS: u64 = 250;
/// Upper frame duration bound in milliseconds for the `Good` (120 Hz headroom) tier.
pub const FRAME_TIME_GOOD_MAX_MS: f32 = 8.3;
/// Upper frame duration bound in milliseconds for the `Warn` (60 Hz budget) tier.
pub const FRAME_TIME_WARN_MAX_MS: f32 = 16.6;
/// Upper ceiling in milliseconds used to normalize frame-time bar heights (`[0.08, 1.0]`).
pub const FRAME_TIME_GRAPH_CEILING_MS: f32 = 25.0;
/// Minimum normalized bar height so sub-millisecond frames remain crisply visible in the HUD graph.
const FRAME_TIME_BAR_MIN_HEIGHT: f32 = 0.08;
/// Microseconds per millisecond.
const US_PER_MS_F32: f32 = 1_000.0;
/// Microseconds per millisecond in double precision.
const US_PER_MS_F64: f64 = 1_000.0;
/// Milliseconds per second.
const MS_PER_SEC_F32: f32 = 1_000.0;
/// Bytes per kilobyte for PTY throughput formatting (`KB/s`).
const BYTES_PER_KB_F32: f32 = 1_024.0;
/// Rolling throughput accumulation window in milliseconds (1 second).
const PTY_THROUGHPUT_WINDOW_MS: u64 = 1_000;
/// Number of 100 ms buckets covering `PTY_THROUGHPUT_WINDOW_MS`.
const PTY_THROUGHPUT_BUCKETS: usize = 10;
/// Duration of each rolling throughput bucket in milliseconds.
const PTY_THROUGHPUT_BUCKET_MS: u64 = 100;
/// Fail-closed error returned when Debug HUD or Benchmark commands run with `debug_mode == false`.
pub const DEBUG_MODE_REQUIRED_ERROR: &str = "enable Debug Mode first (Settings, Cmd+K `Toggle Debug Mode`, or `owo-mux ctl settings set --debug-mode true`)";

/// Number of repetitions of the ANSI/OSC sample lines inside the `vt_parse_throughput` benchmark corpus.
const BENCH_VT_CORPUS_REPS: usize = 128;
/// Chunk size in bytes fed per iteration in the `vt_parse_throughput` benchmark.
const BENCH_VT_CHUNK_BYTES: usize = 8 * 1024;
/// Synthetic item count ranked by the `palette_fuzzy_rank` benchmark.
const BENCH_PALETTE_ITEM_COUNT: usize = 250;
/// Deterministic ambient timestamp passed to `render_ambient_frame` in `ambient_frame_render`.
const BENCH_AMBIENT_NOW_MS: u64 = 12_345;
/// Number of `project_status_bar` calls timed in `status_bar_projection`.
const BENCH_STATUS_BAR_ITERS: usize = 200;
/// Soft budget in microseconds for `vt_parse_throughput` (generous enough for unoptimized debug builds).
const BENCH_VT_BUDGET_US: u64 = 25_000;
/// Soft budget in microseconds for `palette_fuzzy_rank`.
const BENCH_PALETTE_BUDGET_US: u64 = 25_000;
/// Soft budget in microseconds for `ambient_frame_render`.
const BENCH_AMBIENT_BUDGET_US: u64 = 20_000;
/// Soft budget in microseconds for `status_bar_projection`.
const BENCH_STATUS_BAR_BUDGET_US: u64 = 15_000;

/// Color classification tier for a single rendered frame duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrameTimeTier {
    /// Strictly below `8.3 ms` (120 Hz headroom).
    Good,
    /// Between `8.3 ms` and `16.6 ms` inclusive (60 Hz budget).
    Warn,
    /// Strictly above `16.6 ms` (exceeded 60 Hz frame budget).
    Slow,
}

impl FrameTimeTier {
    /// Returns the lowercase wire label for this frame-time tier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Good => "good",
            Self::Warn => "warn",
            Self::Slow => "slow",
        }
    }
}

/// Classifies a frame duration in milliseconds into `Good` (`< 8.3 ms`), `Warn` (`8.3..=16.6 ms`), or `Slow` (`> 16.6 ms`).
pub fn frame_time_tier(ms: f32) -> FrameTimeTier {
    if ms.is_nan() || ms < FRAME_TIME_GOOD_MAX_MS {
        FrameTimeTier::Good
    } else if ms <= FRAME_TIME_WARN_MAX_MS {
        FrameTimeTier::Warn
    } else {
        FrameTimeTier::Slow
    }
}

/// Computes the next monotonic millisecond deadline for the live F3 Debug HUD, or `None` (`0 Hz`) when inactive.
///
/// Guarantees zero background timer overhead whenever `debug_mode == false`, `hud_open == false`,
/// or the cockpit window is unfocused.
pub const fn debug_hud_next_deadline_ms(
    debug_mode: bool,
    hud_open: bool,
    window_is_active: bool,
    interval_ms: u64,
    now_ms: u64,
) -> Option<u64> {
    if !debug_mode || !hud_open || !window_is_active || interval_ms == 0 {
        return None;
    }
    debug_overlay_next_deadline_ms(debug_mode, interval_ms, now_ms)
}

/// Aggregated rolling frame-pacing statistics produced by `FrameTimingRingBuffer::summary`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FrameTimingSummary {
    /// Number of valid recorded frame samples currently in the ring buffer (`0..=120`).
    pub sample_count: usize,
    /// Mean frame rate (`1000.0 / avg_ms`), or `0.0` when empty or `avg_ms == 0.0`.
    pub fps: f32,
    /// Duration of the most recently recorded frame in milliseconds.
    pub last_ms: f32,
    /// Minimum recorded frame duration in milliseconds.
    pub min_ms: f32,
    /// Arithmetic mean frame duration in milliseconds.
    pub avg_ms: f32,
    /// 95th-percentile frame duration in milliseconds (nearest-rank).
    pub p95_ms: f32,
    /// 99th-percentile frame duration in milliseconds (nearest-rank).
    pub p99_ms: f32,
}

impl FrameTimingSummary {
    /// Serializes this summary into a structured JSON object.
    pub fn to_json(&self) -> JsonValue {
        let mut out = BTreeMap::new();
        out.insert(
            "sample_count".into(),
            JsonValue::Integer(i64::try_from(self.sample_count).unwrap_or(i64::MAX)),
        );
        out.insert("fps".into(), JsonValue::Float(f64::from(self.fps)));
        out.insert("last_ms".into(), JsonValue::Float(f64::from(self.last_ms)));
        out.insert("min_ms".into(), JsonValue::Float(f64::from(self.min_ms)));
        out.insert("avg_ms".into(), JsonValue::Float(f64::from(self.avg_ms)));
        out.insert("p95_ms".into(), JsonValue::Float(f64::from(self.p95_ms)));
        out.insert("p99_ms".into(), JsonValue::Float(f64::from(self.p99_ms)));
        JsonValue::Object(out)
    }
}

/// Single normalized frame bar displayed in the Minecraft F3-style frame-time bar chart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameTimingBar {
    /// Raw frame duration in milliseconds.
    pub duration_ms: f32,
    /// Normalized bar height in `[0.08, 1.0]` relative to `FRAME_TIME_GRAPH_CEILING_MS`.
    pub normalized_height: f32,
    /// Semantic color tier (`Good`, `Warn`, `Slow`).
    pub tier: FrameTimeTier,
}

impl FrameTimingBar {
    /// Constructs a `FrameTimingBar` from a raw frame duration in milliseconds.
    pub fn from_ms(duration_ms: f32) -> Self {
        let clamped_ms = if duration_ms.is_finite() && duration_ms >= 0.0 {
            duration_ms
        } else {
            0.0
        };
        let normalized_height =
            (clamped_ms / FRAME_TIME_GRAPH_CEILING_MS).clamp(FRAME_TIME_BAR_MIN_HEIGHT, 1.0);
        Self {
            duration_ms: clamped_ms,
            normalized_height,
            tier: frame_time_tier(clamped_ms),
        }
    }
}

/// Fixed-capacity `120`-frame rolling ring buffer with zero per-frame heap allocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameTimingRingBuffer {
    samples_us: [u32; DEBUG_FRAME_RING_CAPACITY],
    head: usize,
    len: usize,
}

impl Default for FrameTimingRingBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameTimingRingBuffer {
    /// Creates an empty `120`-frame ring buffer allocated inline on the stack.
    pub const fn new() -> Self {
        Self {
            samples_us: [0; DEBUG_FRAME_RING_CAPACITY],
            head: 0,
            len: 0,
        }
    }

    /// Resets all recorded samples to empty without heap activity.
    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    /// Returns the number of currently stored frame samples (`0..=120`).
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` when zero frame samples have been recorded.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Records a single frame duration in microseconds without allocating.
    pub fn record_frame_us(&mut self, duration_us: u32) {
        self.samples_us[self.head] = duration_us;
        self.head = (self.head + 1) % DEBUG_FRAME_RING_CAPACITY;
        if self.len < DEBUG_FRAME_RING_CAPACITY {
            self.len += 1;
        }
    }

    /// Computes rolling `fps`, `last_ms`, `min_ms`, `avg_ms`, `p95_ms`, and `p99_ms` using a stack scratch buffer (zero heap allocation).
    pub fn summary(&self) -> FrameTimingSummary {
        if self.len == 0 {
            return FrameTimingSummary::default();
        }
        let mut sorted = [0u32; DEBUG_FRAME_RING_CAPACITY];
        let start = if self.len == DEBUG_FRAME_RING_CAPACITY {
            self.head
        } else {
            0
        };
        let mut sum_us: u64 = 0;
        for (dst_idx, slot) in sorted.iter_mut().take(self.len).enumerate() {
            let src_idx = (start + dst_idx) % DEBUG_FRAME_RING_CAPACITY;
            let sample = self.samples_us[src_idx];
            *slot = sample;
            sum_us = sum_us.saturating_add(u64::from(sample));
        }
        let last_idx = (self.head + DEBUG_FRAME_RING_CAPACITY - 1) % DEBUG_FRAME_RING_CAPACITY;
        let last_us = self.samples_us[last_idx];

        let active = &mut sorted[..self.len];
        active.sort_unstable();

        let min_us = active[0];
        let p95_idx = nearest_rank_index(self.len, 95);
        let p99_idx = nearest_rank_index(self.len, 99);
        let p95_us = active[p95_idx];
        let p99_us = active[p99_idx];

        let avg_us = (sum_us as f64) / (self.len as f64);
        let avg_ms = (avg_us / US_PER_MS_F64) as f32;
        let fps = if avg_ms > 0.0 {
            MS_PER_SEC_F32 / avg_ms
        } else {
            0.0
        };

        FrameTimingSummary {
            sample_count: self.len,
            fps,
            last_ms: (last_us as f32) / US_PER_MS_F32,
            min_ms: (min_us as f32) / US_PER_MS_F32,
            avg_ms,
            p95_ms: (p95_us as f32) / US_PER_MS_F32,
            p99_ms: (p99_us as f32) / US_PER_MS_F32,
        }
    }

    /// Returns all recorded frame durations in chronological order (oldest to newest) in milliseconds.
    pub fn samples_ms(&self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.len);
        let start = if self.len == DEBUG_FRAME_RING_CAPACITY {
            self.head
        } else {
            0
        };
        for offset in 0..self.len {
            let idx = (start + offset) % DEBUG_FRAME_RING_CAPACITY;
            out.push((self.samples_us[idx] as f32) / US_PER_MS_F32);
        }
        out
    }

    /// Returns up to `max_bars` most recent frame bars in chronological order (oldest to newest).
    pub fn recent_bars(&self, max_bars: usize) -> Vec<FrameTimingBar> {
        if self.len == 0 || max_bars == 0 {
            return Vec::new();
        }
        let count = self.len.min(max_bars);
        let start_oldest = if self.len == DEBUG_FRAME_RING_CAPACITY {
            self.head
        } else {
            0
        };
        let skip = self.len - count;
        let mut bars = Vec::with_capacity(count);
        for offset in skip..self.len {
            let idx = (start_oldest + offset) % DEBUG_FRAME_RING_CAPACITY;
            let ms = (self.samples_us[idx] as f32) / US_PER_MS_F32;
            bars.push(FrameTimingBar::from_ms(ms));
        }
        bars
    }
}

/// Computes the 0-based nearest-rank percentile index for `len >= 1` and `percentile` in `1..=100`.
const fn nearest_rank_index(len: usize, percentile: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let rank = (len.saturating_mul(percentile)).div_ceil(100);
    let idx = rank.saturating_sub(1);
    if idx >= len { len - 1 } else { idx }
}

/// Number of recent echo samples `EchoLatencyEstimator` keeps per pane.
pub const ECHO_LATENCY_RING_CAPACITY: usize = 64;
/// Longest input-to-output gap still counted as an echo; longer gaps are input that never echoed (password prompts, stalled links).
pub const ECHO_LATENCY_MAX_SAMPLE: Duration = Duration::from_secs(2);

/// Returns `true` for writes worth timing as an echo: non-empty and free of `ESC`.
///
/// Terminal query replies, focus reports, bracketed pastes and arrow keys all start with `ESC` and echo nothing (or not right away).
pub fn is_echo_probe_input(bytes: &[u8]) -> bool {
    !bytes.is_empty() && !bytes.contains(&0x1b)
}

/// Rolling echo-latency percentiles for one pane, from `EchoLatencyEstimator::summary`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EchoLatencySummary {
    /// Number of samples in the window (`1..=ECHO_LATENCY_RING_CAPACITY`).
    pub sample_count: usize,
    /// Median keystroke-to-first-output latency (nearest-rank).
    pub p50: Duration,
    /// 90th-percentile keystroke-to-first-output latency (nearest-rank).
    pub p90: Duration,
}

/// Per-pane keystroke-to-first-output latency estimator with caller-supplied timestamps.
///
/// The first input with no output since stamps the pending sample; the next output closes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EchoLatencyEstimator {
    pending_input: Option<Instant>,
    samples_us: [u32; ECHO_LATENCY_RING_CAPACITY],
    head: usize,
    len: usize,
}

impl Default for EchoLatencyEstimator {
    fn default() -> Self {
        Self::new()
    }
}

impl EchoLatencyEstimator {
    /// Creates an estimator with no samples and no pending input.
    pub const fn new() -> Self {
        Self {
            pending_input: None,
            samples_us: [0; ECHO_LATENCY_RING_CAPACITY],
            head: 0,
            len: 0,
        }
    }

    /// Notes input written to the pane at `now`; keeps the earlier stamp while it can still be answered.
    pub fn record_input(&mut self, now: Instant) {
        if self
            .pending_input
            .is_none_or(|sent| now.saturating_duration_since(sent) > ECHO_LATENCY_MAX_SAMPLE)
        {
            self.pending_input = Some(now);
        }
    }

    /// Notes output read from the pane at `now`, closing the pending sample if there is one.
    pub fn record_output(&mut self, now: Instant) {
        let Some(sent) = self.pending_input.take() else {
            return;
        };
        let latency = now.saturating_duration_since(sent);
        if latency > ECHO_LATENCY_MAX_SAMPLE {
            return;
        }
        self.samples_us[self.head] = u32::try_from(latency.as_micros()).unwrap_or(u32::MAX);
        self.head = (self.head + 1) % ECHO_LATENCY_RING_CAPACITY;
        self.len = (self.len + 1).min(ECHO_LATENCY_RING_CAPACITY);
    }

    /// Returns `p50` / `p90` over the window, or `None` before the first sample.
    pub fn summary(&self) -> Option<EchoLatencySummary> {
        if self.len == 0 {
            return None;
        }
        let mut sorted = [0u32; ECHO_LATENCY_RING_CAPACITY];
        sorted[..self.len].copy_from_slice(&self.samples_us[..self.len]);
        let active = &mut sorted[..self.len];
        active.sort_unstable();
        let at = |percentile| {
            Duration::from_micros(u64::from(active[nearest_rank_index(self.len, percentile)]))
        };
        Some(EchoLatencySummary {
            sample_count: self.len,
            p50: at(50),
            p90: at(90),
        })
    }
}

/// Fixed-size rolling 1-second PTY throughput and VT parse duration tracker (zero heap allocations).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PtyThroughputTracker {
    bucket_epochs: [u64; PTY_THROUGHPUT_BUCKETS],
    bucket_bytes: [u64; PTY_THROUGHPUT_BUCKETS],
    last_vt_parse_us: u32,
}

impl Default for PtyThroughputTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl PtyThroughputTracker {
    /// Creates an empty zero-allocation PTY throughput tracker.
    pub const fn new() -> Self {
        Self {
            bucket_epochs: [u64::MAX; PTY_THROUGHPUT_BUCKETS],
            bucket_bytes: [0; PTY_THROUGHPUT_BUCKETS],
            last_vt_parse_us: 0,
        }
    }

    /// Resets accumulated throughput buckets and VT timing.
    pub fn clear(&mut self) {
        self.bucket_epochs = [u64::MAX; PTY_THROUGHPUT_BUCKETS];
        self.bucket_bytes = [0; PTY_THROUGHPUT_BUCKETS];
        self.last_vt_parse_us = 0;
    }

    /// Records a PTY output chunk size and its VT parse duration in microseconds at monotonic `now_ms`.
    pub fn record_chunk(&mut self, bytes: usize, vt_parse_us: u32, now_ms: u64) {
        let epoch = now_ms / PTY_THROUGHPUT_BUCKET_MS;
        let slot = (epoch as usize) % PTY_THROUGHPUT_BUCKETS;
        if self.bucket_epochs[slot] != epoch {
            self.bucket_epochs[slot] = epoch;
            self.bucket_bytes[slot] = 0;
        }
        self.bucket_bytes[slot] = self.bucket_bytes[slot].saturating_add(bytes as u64);
        self.last_vt_parse_us = vt_parse_us;
    }

    /// Computes rolling PTY throughput in `KB/s` across the trailing 1-second window ending at `now_ms`.
    pub fn throughput_kb_per_sec(&self, now_ms: u64) -> f32 {
        let current_epoch = now_ms / PTY_THROUGHPUT_BUCKET_MS;
        let window_buckets = PTY_THROUGHPUT_WINDOW_MS / PTY_THROUGHPUT_BUCKET_MS;
        let mut total_bytes: u64 = 0;
        for idx in 0..PTY_THROUGHPUT_BUCKETS {
            let epoch = self.bucket_epochs[idx];
            if epoch != u64::MAX
                && epoch <= current_epoch
                && current_epoch.saturating_sub(epoch) < window_buckets
            {
                total_bytes = total_bytes.saturating_add(self.bucket_bytes[idx]);
            }
        }
        (total_bytes as f32) / BYTES_PER_KB_F32
    }

    /// Returns the most recently recorded VT parse duration in microseconds.
    pub const fn last_vt_parse_us(&self) -> u32 {
        self.last_vt_parse_us
    }
}

/// Single measured workload entry inside `DebugBenchmarkSuiteReport`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugBenchmarkMetric {
    /// Stable snake_case benchmark identifier.
    pub name: String,
    /// Human-readable metric summary rendered inside the F3 HUD and JSON output.
    pub value_label: String,
    /// Wall-clock duration of this benchmark in microseconds.
    pub elapsed_us: u64,
    /// Soft target budget in microseconds for `passed` classification.
    pub budget_us: u64,
    /// `true` when `elapsed_us <= budget_us`.
    pub passed: bool,
}

impl DebugBenchmarkMetric {
    /// Serializes this metric into a structured JSON object.
    pub fn to_json(&self) -> JsonValue {
        let mut out = BTreeMap::new();
        out.insert("name".into(), JsonValue::String(self.name.clone()));
        out.insert(
            "value_label".into(),
            JsonValue::String(self.value_label.clone()),
        );
        out.insert(
            "elapsed_us".into(),
            JsonValue::Integer(i64::try_from(self.elapsed_us).unwrap_or(i64::MAX)),
        );
        out.insert(
            "budget_us".into(),
            JsonValue::Integer(i64::try_from(self.budget_us).unwrap_or(i64::MAX)),
        );
        out.insert("passed".into(), JsonValue::Bool(self.passed));
        JsonValue::Object(out)
    }
}

/// Complete structured report produced by `run_debug_benchmark_suite`.
#[derive(Debug, Clone, PartialEq)]
pub struct DebugBenchmarkSuiteReport {
    /// Combined wall-clock duration of the full suite in milliseconds.
    pub total_elapsed_ms: f64,
    /// `true` when every benchmark metric stayed within its soft budget.
    pub all_passed: bool,
    /// Ordered list of individual benchmark results.
    pub results: Vec<DebugBenchmarkMetric>,
}

impl DebugBenchmarkSuiteReport {
    /// Serializes this benchmark report into a structured JSON object for CLI and MCP parity.
    pub fn to_json(&self) -> JsonValue {
        let mut out = BTreeMap::new();
        out.insert(
            "total_elapsed_ms".into(),
            JsonValue::Float(self.total_elapsed_ms),
        );
        out.insert("all_passed".into(), JsonValue::Bool(self.all_passed));
        out.insert(
            "results".into(),
            JsonValue::Array(
                self.results
                    .iter()
                    .map(DebugBenchmarkMetric::to_json)
                    .collect(),
            ),
        );
        JsonValue::Object(out)
    }
}

/// Pure view-model rendered by the Minecraft F3-style translucent Debug HUD overlay.
#[derive(Debug, Clone, PartialEq)]
pub struct DebugHudSnapshot {
    /// Rolling 120-frame pacing statistics (`fps`, `last`, `min`, `avg`, `p95`, `p99`).
    pub frame_summary: FrameTimingSummary,
    /// Recent chronological frame bars for the color-coded bar graph (`48`–`60` bars).
    pub recent_bars: Vec<FrameTimingBar>,
    /// Active Session display title, or `"none"` when no Session is active.
    pub active_session_title: String,
    /// Active Session's Host display label (e.g. `"Local"` or remote SSH alias).
    pub active_host_label: String,
    /// Rolling active-window PTY ingestion throughput in `KB/s`.
    pub pty_throughput_kb_s: f32,
    /// Last recorded VT parse batch duration in microseconds.
    pub last_vt_parse_us: u32,
    /// Active terminal grid width in character columns.
    pub grid_cols: u16,
    /// Active terminal grid height in character rows.
    pub grid_rows: u16,
    /// Total count of currently open Sessions across all Hosts.
    pub active_sessions_count: usize,
    /// Optional remote SSH/tmux RTT or poll latency in milliseconds when the active Session is remote.
    pub remote_latency_ms: Option<u32>,
    /// Keystroke-to-first-output latency of the active Session when it is a remote pane with samples, as seen by the UI thread.
    pub echo_latency: Option<EchoLatencySummary>,
    /// Active ambient visualization preset label (or `"Hidden"`).
    pub ambient_preset_label: String,
    /// Active ambient animation rate in Hz (`0` when hidden).
    pub ambient_hz: u32,
    /// Active Center Stage view label (`"Terminal"`, `"OwO UI"`, `"Artifact"`).
    pub center_stage_kind: String,
    /// Active Right Context Drawer plugin label (`"Tickets"`, `"Artifacts"`, `"Dictation"`, `"Control"`, `"Hidden"`, or WASM id).
    pub right_drawer_plugin: String,
    /// Optional latest active-Host CPU utilization percentage.
    pub host_cpu_percent: Option<f32>,
    /// Optional latest active-Host used RAM bytes.
    pub host_ram_used_bytes: Option<u64>,
    /// Optional latest active-Host total RAM bytes.
    pub host_ram_total_bytes: Option<u64>,
    /// Optional latest active-Host used Disk bytes.
    pub host_disk_used_bytes: Option<u64>,
    /// Optional latest active-Host total Disk bytes.
    pub host_disk_total_bytes: Option<u64>,
    /// `true` while an asynchronous in-app benchmark run is currently executing.
    pub benchmark_running: bool,
    /// Latest completed in-app benchmark suite report, if run.
    pub latest_benchmark: Option<DebugBenchmarkSuiteReport>,
    /// Total number of `LogLevel::Error` events recorded in this process.
    pub error_count: u64,
    /// Latest `ERROR` message summary from the in-memory log ring buffer, if any.
    pub latest_error: Option<String>,
}

/// Runs the fast, repeatable 4-workload core benchmark suite (`< 80 ms` total) and returns a structured report.
///
/// `vt` is the terminal the `vt_parse_throughput` workload feeds; the app passes a fresh ghostty-vt backend.
pub fn run_debug_benchmark_suite(vt: &mut dyn TerminalBackend) -> DebugBenchmarkSuiteReport {
    let suite_start = Instant::now();
    let results = vec![
        bench_vt_parse_throughput(vt),
        bench_palette_fuzzy_rank(),
        bench_ambient_frame_render(),
        bench_status_bar_projection(),
    ];
    let total_elapsed_ms = suite_start.elapsed().as_secs_f64() * 1_000.0;
    let all_passed = results.iter().all(|metric| metric.passed);
    DebugBenchmarkSuiteReport {
        total_elapsed_ms,
        all_passed,
        results,
    }
}

/// Benchmarks realistic ANSI SGR + OSC VT parsing through `vt` plus artifact-stream scanning throughput (`MB/s`).
fn bench_vt_parse_throughput(vt: &mut dyn TerminalBackend) -> DebugBenchmarkMetric {
    const SAMPLE_LINES: [&[u8]; 5] = [
        b"\x1b]133;A\x07dev@workstation ~/workspace/owo-mux % \x1b]133;B\x07cargo test --workspace\r\n",
        b"\x1b]7501;state=working:progress=42:ctx=38\x1b\\\x1b[1;38;2;122;184;255m   Compiling\x1b[0m owo-mux-core v0.1.0\r\n",
        b"\x1b[38;2;251;191;36mrunning 64 tests\x1b[0m \x1b[2;38;2;148;163;184m[release-profile]\x1b[0m\r\n",
        b"Report saved to /workspace/reports/perf-summary.html \x1b]9;4;1;75\x07\r\n",
        b"\x1b]7501;state=done:progress=100\x1b\\\x1b]133;D;0\x07    Finished test suite in 1.04s\r\n",
    ];
    let mut corpus = Vec::with_capacity(BENCH_VT_CORPUS_REPS * 440);
    for _ in 0..BENCH_VT_CORPUS_REPS {
        for line in SAMPLE_LINES {
            corpus.extend_from_slice(line);
        }
    }

    let mut artifact_scanner = ArtifactStreamScanner::new();
    let mut artifact_candidates = Vec::with_capacity(32);

    let start = Instant::now();
    for chunk in corpus.chunks(BENCH_VT_CHUNK_BYTES) {
        artifact_candidates.clear();
        if let Err(err) = vt.feed_bytes(chunk) {
            return DebugBenchmarkMetric {
                name: "vt_parse_throughput".into(),
                value_label: format!("error: {err}"),
                elapsed_us: 0,
                budget_us: BENCH_VT_BUDGET_US,
                passed: false,
            };
        }
        black_box(vt.drain_events().len());
        artifact_scanner.feed(chunk, &mut artifact_candidates);
        black_box(artifact_candidates.len());
    }
    let elapsed_us = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
    let secs = (elapsed_us.max(1) as f64) / 1_000_000.0;
    let mb_per_sec = (corpus.len() as f64 / 1_000_000.0) / secs;

    DebugBenchmarkMetric {
        name: "vt_parse_throughput".into(),
        value_label: format!("{mb_per_sec:.1} MB/s ({elapsed_us}us)"),
        elapsed_us,
        budget_us: BENCH_VT_BUDGET_US,
        passed: elapsed_us <= BENCH_VT_BUDGET_US,
    }
}

/// Benchmarks `rank_palette_items` over a synthetic 250-item corpus.
fn bench_palette_fuzzy_rank() -> DebugBenchmarkMetric {
    let mut items = Vec::with_capacity(BENCH_PALETTE_ITEM_COUNT);
    for idx in 0..BENCH_PALETTE_ITEM_COUNT {
        let (category, title, subtitle, keywords) = match idx % 4 {
            0 => (
                PaletteCategory::Action,
                format!("Toggle Performance HUD Preset #{idx}"),
                "Developer diagnostics · Debug Mode overlay".to_string(),
                "debug hud f3 performance benchmark fps metrics".to_string(),
            ),
            1 => (
                PaletteCategory::Session,
                format!("Session worker-{idx:03} · feature/perf-bench"),
                "local · running · ctx 42%".to_string(),
                "session terminal agent ssh tmux".to_string(),
            ),
            2 => (
                PaletteCategory::Artifact,
                format!("Benchmark Report #{idx} (HTML)"),
                format!("/workspace/reports/bench-{idx}.html"),
                "artifact html report chart performance".to_string(),
            ),
            _ => (
                PaletteCategory::Ticket,
                format!("#{idx} Optimize frame pacing and VT scanner"),
                "ready-for-agent · OwO-Workshop/owo-mux".to_string(),
                "ticket issue perf bench hud".to_string(),
            ),
        };
        items.push(PaletteItem {
            id: format!("bench-item-{idx}"),
            category,
            title,
            subtitle,
            keywords,
            shortcut: None,
            default_priority: u32::try_from(idx).unwrap_or(u32::MAX),
            kind: PaletteItemKind::Session {
                session_id: SessionId::new(u64::try_from(idx + 1).unwrap_or(1)),
                status: SessionStatus::Running,
                is_active: idx == 0,
            },
        });
    }

    let start = Instant::now();
    let ranked = rank_palette_items("perf hud bench", &items, DEFAULT_MAX_PALETTE_RESULTS);
    black_box(ranked.len());
    let elapsed_us = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
    let items_per_ms = (BENCH_PALETTE_ITEM_COUNT as f64) / ((elapsed_us.max(1) as f64) / 1_000.0);

    DebugBenchmarkMetric {
        name: "palette_fuzzy_rank".into(),
        value_label: format!("{elapsed_us}us ({items_per_ms:.0} items/ms)"),
        elapsed_us,
        budget_us: BENCH_PALETTE_BUDGET_US,
        passed: elapsed_us <= BENCH_PALETTE_BUDGET_US,
    }
}

/// Benchmarks rendering one `160x18` RGBA frame of `AmbientPreset::TopographicIsolines`.
fn bench_ambient_frame_render() -> DebugBenchmarkMetric {
    let mut rgba = vec![0u8; AMBIENT_FRAME_WIDTH * AMBIENT_FRAME_HEIGHT * 4];
    let start = Instant::now();
    render_ambient_frame(
        AmbientPreset::TopographicIsolines,
        AMBIENT_FRAME_WIDTH,
        AMBIENT_FRAME_HEIGHT,
        BENCH_AMBIENT_NOW_MS,
        &mut rgba,
    );
    black_box(rgba[0]);
    let elapsed_us = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);

    DebugBenchmarkMetric {
        name: "ambient_frame_render".into(),
        value_label: format!("{elapsed_us}us (TopographicIsolines)"),
        elapsed_us,
        budget_us: BENCH_AMBIENT_BUDGET_US,
        passed: elapsed_us <= BENCH_AMBIENT_BUDGET_US,
    }
}

/// Benchmarks projecting `StatusBarView` 200 times from a realistic telemetry and system-metrics input.
fn bench_status_bar_projection() -> DebugBenchmarkMetric {
    let usage = UsageCacheState::Missing;
    let metrics = SystemMetricsSnapshot {
        host_id: HostId::new("local"),
        collected_at_epoch_secs: 1_765_000_000,
        cpu: CpuMetrics {
            global_percent: 28.5,
            per_core_percent: vec![24.0, 33.0, 29.5, 27.5],
        },
        memory: MemoryMetrics {
            ram_used_bytes: 12 * 1024 * 1024 * 1024,
            ram_total_bytes: 32 * 1024 * 1024 * 1024,
            swap_used_bytes: 0,
            swap_total_bytes: 0,
        },
        storage: vec![StorageVolume {
            mount_point: "/".into(),
            used_bytes: 210 * 1024 * 1024 * 1024,
            total_bytes: 512 * 1024 * 1024 * 1024,
        }],
        top_processes: Vec::new(),
        agent_usage: UsageCacheState::Missing,
        raw_cpu_ticks: None,
    };
    let input = StatusBarInput {
        settings: StatusBarSettings::default(),
        telemetry: SessionTelemetry {
            context_used_percent: Some(42),
            active_subagents: Some(2),
            ..Default::default()
        },
        usage: &usage,
        now_epoch_secs: 1_765_000_005,
        keep_alive_enabled: true,
        active_host_label: Some("Local"),
        system_metrics: Some(&metrics),
    };

    let start = Instant::now();
    for _ in 0..BENCH_STATUS_BAR_ITERS {
        let projected = project_status_bar(&input);
        black_box(projected.is_some());
    }
    let elapsed_us = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
    let avg_us = (elapsed_us as f64) / (BENCH_STATUS_BAR_ITERS as f64);

    DebugBenchmarkMetric {
        name: "status_bar_projection".into(),
        value_label: format!("{avg_us:.2}us/op ({elapsed_us}us)"),
        elapsed_us,
        budget_us: BENCH_STATUS_BAR_BUDGET_US,
        passed: elapsed_us <= BENCH_STATUS_BAR_BUDGET_US,
    }
}
