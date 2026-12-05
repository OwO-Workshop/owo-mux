//! Microbenchmark for `GhosttyTerminalBackend::snapshot()` and `TerminalSnapshot::clone()`
//! on dense `120x40` and `220x65` grids at 0%, 5%, and 100% dirty-row rates with a counting allocator.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::error::Error;
use std::hint::black_box;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, compiler_fence};
use std::time::Instant;

use common::{
    AGENT_CAPTURES, DEFAULT_CELL_HEIGHT_PX, DEFAULT_CELL_WIDTH_PX, MIN_SAMPLES, US_PER_SEC,
    WARMUP_ITERS, load_capture,
    percentile_f64,
};
use owo_mux_app::GhosttyTerminalBackend;
use owo_mux_core::{TerminalBackend, TerminalSize};

/// Terminal grid dimensions `(cols, rows)` exercised by this benchmark.
const GRID_SIZES: [(u16, u16); 2] = [(120, 40), (220, 65)];
/// Percentage of viewport rows dirtied before each `snapshot()` call.
const DIRTY_PERCENTAGES: [usize; 3] = [0, 5, 100];
/// Number of unmeasured warmup frames before collecting timing samples.
const WARMUP_FRAMES: usize = WARMUP_ITERS;
/// Number of uninstrumented timed frames per `(grid, dirty_pct)` cell for p50/p95/p99 statistics.
const SAMPLE_FRAMES: usize = MIN_SAMPLES;
/// Percentage denominator used when mapping `DIRTY_PERCENTAGES` to dirty row counts.
const PERCENT_DENOM: usize = 100;
/// Estimated per-row ANSI escape overhead in bytes when preallocating dense test payloads.
const ROW_ANSI_OVERHEAD_BYTES: usize = 32;
/// Number of distinct ASCII letters cycled per row cell when synthesizing dense grids.
const GLYPH_ALPHABET_SPAN: usize = 12;
/// Red channel base and step used to synthesize varied 24-bit SGR row colors.
const SGR_RED_BASE: usize = 80;
/// Red channel stride per row.
const SGR_RED_STRIDE: usize = 13;
/// Red channel modulus keeping RGB components within `u8`.
const SGR_RED_MOD: usize = 160;
/// Green channel base value for dense SGR rows.
const SGR_GREEN_BASE: usize = 110;
/// Green channel stride per row.
const SGR_GREEN_STRIDE: usize = 7;
/// Green channel modulus keeping RGB components within `u8`.
const SGR_GREEN_MOD: usize = 130;
/// Blue channel base value for dense SGR rows.
const SGR_BLUE_BASE: usize = 150;
/// Blue channel stride per row.
const SGR_BLUE_STRIDE: usize = 17;
/// Blue channel modulus keeping RGB components within `u8`.
const SGR_BLUE_MOD: usize = 100;
/// Percentiles reported for each operation (`p50`, `p95`, `p99`).
const P50: usize = 50;
/// 95th percentile rank reported for latency.
const P95: usize = 95;
/// 99th percentile rank reported for latency.
const P99: usize = 99;

/// Counting gate restricting heap allocation stats strictly to the dedicated counting pass.
static COUNTING_ENABLED: AtomicBool = AtomicBool::new(false);
/// Total heap allocations (`alloc`, `alloc_zeroed`, `realloc`) recorded while `COUNTING_ENABLED` is true.
static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
/// Total heap bytes requested while `COUNTING_ENABLED` is true (gross allocation bytes per call).
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

/// Global allocator wrapper counting allocations and bytes delegated to `std::alloc::System`.
struct CountingAllocator;

// SAFETY: Every method delegates directly to `std::alloc::System` with identical layouts and pointers,
// performing only lock-free atomic increments without re-entering the allocator.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Forwarded directly to `std::alloc::System::alloc` under the caller's `GlobalAlloc` contract.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() && COUNTING_ENABLED.load(Ordering::Acquire) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Forwarded directly to `std::alloc::System::alloc_zeroed` under the caller's contract.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() && COUNTING_ENABLED.load(Ordering::Acquire) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: Forwarded directly to `std::alloc::System::realloc` under the caller's contract.
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() && COUNTING_ENABLED.load(Ordering::Acquire) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            // Count net buffer growth (clamped at 0 on shrink) so in-place shrinks do not overcount.
            let added = new_size.saturating_sub(layout.size());
            ALLOC_BYTES.fetch_add(added as u64, Ordering::Relaxed);
        }
        new_ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Forwarded directly to `std::alloc::System::dealloc` under the caller's contract.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL_ALLOCATOR: CountingAllocator = CountingAllocator;

/// RAII guard guaranteeing `COUNTING_ENABLED` is reset even if a measured closure returns early.
struct CountingGuard;

impl CountingGuard {
    /// Resets allocation counters and enables global allocation tracking.
    fn start() -> Self {
        ALLOC_COUNT.store(0, Ordering::Relaxed);
        ALLOC_BYTES.store(0, Ordering::Relaxed);
        compiler_fence(Ordering::SeqCst);
        COUNTING_ENABLED.store(true, Ordering::Release);
        Self
    }

    /// Disables allocation tracking and returns `(alloc_count, alloc_bytes)`.
    fn finish(self) -> AllocMetrics {
        COUNTING_ENABLED.store(false, Ordering::Release);
        compiler_fence(Ordering::SeqCst);
        AllocMetrics {
            alloc_count: ALLOC_COUNT.load(Ordering::Relaxed),
            alloc_bytes: ALLOC_BYTES.load(Ordering::Relaxed),
        }
    }
}

impl Drop for CountingGuard {
    fn drop(&mut self) {
        COUNTING_ENABLED.store(false, Ordering::Release);
    }
}

/// Captured heap allocation count and byte total for one measured frame.
struct AllocMetrics {
    /// Number of heap allocation calls executed during the frame.
    alloc_count: u64,
    /// Total heap bytes allocated during the frame.
    alloc_bytes: u64,
}

/// Runs `op` once under `CountingGuard` and returns its output alongside exact heap allocation stats.
fn count_allocs<T>(op: impl FnOnce() -> T) -> (T, AllocMetrics) {
    let guard = CountingGuard::start();
    let value = op();
    let metrics = guard.finish();
    (value, metrics)
}

/// Builds a dense ANSI byte payload that writes styled non-blank glyphs across `row_count` rows.
fn build_dense_rows_payload(cols: u16, row_count: usize, variant: u8) -> Vec<u8> {
    let cols_usize = usize::from(cols);
    let mut payload = Vec::with_capacity(row_count * (cols_usize + ROW_ANSI_OVERHEAD_BYTES));
    let marker = if variant.is_multiple_of(2) {
        b'A'
    } else {
        b'M'
    };

    for row in 0..row_count {
        let row_one_based = row + 1;
        let r = SGR_RED_BASE + ((row * SGR_RED_STRIDE) % SGR_RED_MOD);
        let g = SGR_GREEN_BASE + ((row * SGR_GREEN_STRIDE) % SGR_GREEN_MOD);
        let b = SGR_BLUE_BASE + ((row * SGR_BLUE_STRIDE) % SGR_BLUE_MOD);
        let header = format!("\x1b[{row_one_based};1H\x1b[1;38;2;{r};{g};{b}m");
        payload.extend_from_slice(header.as_bytes());
        for col in 0..cols_usize {
            let ch = marker + ((row + col) % GLYPH_ALPHABET_SPAN) as u8;
            payload.push(ch);
        }
        payload.extend_from_slice(b"\x1b[0m");
    }
    payload
}

/// Benchmarks `GhosttyTerminalBackend::snapshot()` and `TerminalSnapshot::clone()` for one cell.
///
/// Latency is measured with allocator counting disabled so atomic counter increments never skew
/// microsecond percentiles; a separate single pass captures exact heap allocation counts and bytes.
fn bench_grid_case(cols: u16, rows: u16, dirty_pct: usize) -> Result<(), Box<dyn Error>> {
    let size = TerminalSize::new(cols, rows, DEFAULT_CELL_WIDTH_PX, DEFAULT_CELL_HEIGHT_PX)?;
    let mut backend = GhosttyTerminalBackend::new(size)?;

    let full_init = build_dense_rows_payload(cols, usize::from(rows), 0);
    backend.feed_bytes(&full_init)?;
    let _ = backend.drain_events();
    let _ = black_box(backend.snapshot()?);

    let dirty_rows = if dirty_pct == 0 {
        0
    } else {
        (usize::from(rows) * dirty_pct)
            .div_ceil(PERCENT_DENOM)
            .max(1)
    };
    let dirty_payload_even = build_dense_rows_payload(cols, dirty_rows, 0);
    let dirty_payload_odd = build_dense_rows_payload(cols, dirty_rows, 1);

    let mut snap_us = Vec::with_capacity(SAMPLE_FRAMES);
    let mut clone_us = Vec::with_capacity(SAMPLE_FRAMES);
    let mut shared_us = Vec::with_capacity(SAMPLE_FRAMES);
    let mut arc_clone_us = Vec::with_capacity(SAMPLE_FRAMES);

    for frame in 0..(WARMUP_FRAMES + SAMPLE_FRAMES) {
        if dirty_rows > 0 {
            let patch = if frame.is_multiple_of(2) {
                &dirty_payload_odd
            } else {
                &dirty_payload_even
            };
            backend.feed_bytes(patch)?;
            let _ = backend.drain_events();
        }

        let snap_start = Instant::now();
        let snapshot = backend.snapshot()?;
        let snap_elapsed_us = snap_start.elapsed().as_secs_f64() * US_PER_SEC;
        black_box(&snapshot);

        let clone_start = Instant::now();
        let cloned = snapshot.clone();
        let clone_elapsed_us = clone_start.elapsed().as_secs_f64() * US_PER_SEC;
        black_box(&cloned);

        if frame >= WARMUP_FRAMES {
            snap_us.push(snap_elapsed_us);
            clone_us.push(clone_elapsed_us);
        }

        drop(cloned);
        drop(snapshot);
    }

    for frame in 0..(WARMUP_FRAMES + SAMPLE_FRAMES) {
        if dirty_rows > 0 {
            let patch = if frame.is_multiple_of(2) {
                &dirty_payload_odd
            } else {
                &dirty_payload_even
            };
            backend.feed_bytes(patch)?;
            let _ = backend.drain_events();
        }

        let shared_start = Instant::now();
        let shared = backend.snapshot_shared()?;
        let shared_elapsed_us = shared_start.elapsed().as_secs_f64() * US_PER_SEC;
        black_box(&shared);

        let arc_start = Instant::now();
        let shared_clone = std::sync::Arc::clone(&shared);
        let arc_elapsed_us = arc_start.elapsed().as_secs_f64() * US_PER_SEC;
        black_box(&shared_clone);

        if frame >= WARMUP_FRAMES {
            shared_us.push(shared_elapsed_us);
            arc_clone_us.push(arc_elapsed_us);
        }

        drop(shared_clone);
        drop(shared);
    }

    if dirty_rows > 0 {
        backend.feed_bytes(&dirty_payload_odd)?;
        let _ = backend.drain_events();
    }
    let (snap_res, snap_allocs) = count_allocs(|| backend.snapshot());
    let counted_snapshot = snap_res?;
    black_box(&counted_snapshot);
    let (counted_clone, clone_allocs) = count_allocs(|| counted_snapshot.clone());
    black_box(&counted_clone);
    drop(counted_clone);
    drop(counted_snapshot);

    if dirty_rows > 0 {
        backend.feed_bytes(&dirty_payload_even)?;
        let _ = backend.drain_events();
    }
    let (shared_res, shared_allocs) = count_allocs(|| backend.snapshot_shared());
    let counted_shared = shared_res?;
    black_box(&counted_shared);
    let (counted_arc_clone, arc_clone_allocs) =
        count_allocs(|| std::sync::Arc::clone(&counted_shared));
    black_box(&counted_arc_clone);
    drop(counted_arc_clone);
    drop(counted_shared);

    let grid_label = format!("{cols}x{rows}");
    let dirty_label = format!("{dirty_pct}%");
    println!(
        "{:<10} {:>7} {:>6} {:>10.1} {:>10.1} {:>10.1} {:>10} {:>12}",
        "snapshot",
        grid_label,
        dirty_label,
        percentile_f64(&snap_us, P50),
        percentile_f64(&snap_us, P95),
        percentile_f64(&snap_us, P99),
        snap_allocs.alloc_count,
        snap_allocs.alloc_bytes,
    );
    println!(
        "{:<10} {:>7} {:>6} {:>10.1} {:>10.1} {:>10.1} {:>10} {:>12}",
        "clone",
        grid_label,
        dirty_label,
        percentile_f64(&clone_us, P50),
        percentile_f64(&clone_us, P95),
        percentile_f64(&clone_us, P99),
        clone_allocs.alloc_count,
        clone_allocs.alloc_bytes,
    );
    println!(
        "{:<10} {:>7} {:>6} {:>10.1} {:>10.1} {:>10.1} {:>10} {:>12}",
        "snap_arc",
        grid_label,
        dirty_label,
        percentile_f64(&shared_us, P50),
        percentile_f64(&shared_us, P95),
        percentile_f64(&shared_us, P99),
        shared_allocs.alloc_count,
        shared_allocs.alloc_bytes,
    );
    println!(
        "{:<10} {:>7} {:>6} {:>10.1} {:>10.1} {:>10.1} {:>10} {:>12}",
        "arc_clone",
        grid_label,
        dirty_label,
        percentile_f64(&arc_clone_us, P50),
        percentile_f64(&arc_clone_us, P95),
        percentile_f64(&arc_clone_us, P99),
        arc_clone_allocs.alloc_count,
        arc_clone_allocs.alloc_bytes,
    );
    let prefix = format!("snapshot_bench/{grid_label}/dirty{dirty_pct}");
    common::record(&format!("{prefix}/snapshot"), "us", &snap_us)?;
    common::record(&format!("{prefix}/clone"), "us", &clone_us)?;
    common::record(&format!("{prefix}/snap_arc"), "us", &shared_us)?;
    common::record(&format!("{prefix}/arc_clone"), "us", &arc_clone_us)?;

    Ok(())
}

/// Bytes fed per frame when replaying a real agent capture (`pipe-pane` keeps no write boundaries).
const CAPTURE_FRAME_BYTES: usize = 512;

/// Benchmarks `snapshot_shared()` after each `CAPTURE_FRAME_BYTES` frame of a real agent capture, replayed
/// until `WARMUP_FRAMES + SAMPLE_FRAMES` frames ran.
fn bench_capture_case(cols: u16, rows: u16, name: &str) -> Result<(), Box<dyn Error>> {
    let size = TerminalSize::new(cols, rows, DEFAULT_CELL_WIDTH_PX, DEFAULT_CELL_HEIGHT_PX)?;
    let mut backend = GhosttyTerminalBackend::new(size)?;
    let capture = load_capture(name)?;
    let mut shared_us = Vec::with_capacity(SAMPLE_FRAMES);
    for (frame, chunk) in capture
        .chunks(CAPTURE_FRAME_BYTES)
        .cycle()
        .take(WARMUP_FRAMES + SAMPLE_FRAMES)
        .enumerate()
    {
        backend.feed_bytes(chunk)?;
        let _ = backend.drain_events();
        let start = Instant::now();
        let shared = backend.snapshot_shared()?;
        let elapsed_us = start.elapsed().as_secs_f64() * US_PER_SEC;
        black_box(&shared);
        if frame >= WARMUP_FRAMES {
            shared_us.push(elapsed_us);
        }
    }
    println!(
        "{:<10} {:>7} {:>6} {:>10.1} {:>10.1} {:>10.1}   {name}",
        "snap_cap",
        format!("{cols}x{rows}"),
        "frame",
        percentile_f64(&shared_us, P50),
        percentile_f64(&shared_us, P95),
        percentile_f64(&shared_us, P99),
    );
    common::record(&capture_id(cols, rows, name), "us", &shared_us)
}

/// Metric id for one capture replay's `snapshot_shared()` cost, e.g. `snapshot_bench/120x40/capture/claude_reply`.
fn capture_id(cols: u16, rows: u16, name: &str) -> String {
    format!("snapshot_bench/{cols}x{rows}/capture/{name}")
}

/// Runs all grid-size and dirty-row benchmark scenarios.
fn run() -> Result<(), Box<dyn Error>> {
    common::init()?;
    println!("=== snapshot_bench (warmup={WARMUP_FRAMES}, samples={SAMPLE_FRAMES}) ===");
    println!(
        "{:<10} {:>7} {:>6} {:>10} {:>10} {:>10} {:>10} {:>12}",
        "op", "grid", "dirty", "p50_us", "p95_us", "p99_us", "allocs", "bytes/frame"
    );

    for &(cols, rows) in &GRID_SIZES {
        for &dirty_pct in &DIRTY_PERCENTAGES {
            if !common::selected(&format!("snapshot_bench/{cols}x{rows}/dirty{dirty_pct}/")) {
                continue;
            }
            bench_grid_case(cols, rows, dirty_pct)?;
        }
        for name in AGENT_CAPTURES {
            if common::selected(&capture_id(cols, rows, name)) {
                bench_capture_case(cols, rows, name)?;
            }
        }
    }

    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("snapshot_bench failed: {err}");
            ExitCode::FAILURE
        }
    }
}
