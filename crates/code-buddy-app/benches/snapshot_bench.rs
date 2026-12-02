//! Microbenchmark for `GhosttyTerminalBackend::snapshot()` and `TerminalSnapshot::clone()`
//! on dense `120x40` and `220x65` grids at 0%, 5%, and 100% dirty-row rates with a counting allocator.

use std::alloc::{GlobalAlloc, Layout, System};
use std::fmt;
use std::hint::black_box;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use code_buddy_app::GhosttyTerminalBackend;
use code_buddy_core::{CoreError, TerminalBackend, TerminalSize};

/// Terminal grid dimensions `(cols, rows)` exercised by this benchmark.
const GRID_SIZES: [(u16, u16); 2] = [(120, 40), (220, 65)];
/// Percentage of viewport rows dirtied before each `snapshot()` call.
const DIRTY_PERCENTAGES: [usize; 3] = [0, 5, 100];
/// Default monospace cell width in pixels.
const CELL_WIDTH_PX: u32 = 8;
/// Default monospace cell height in pixels.
const CELL_HEIGHT_PX: u32 = 19;
/// Number of unmeasured warmup frames before collecting timing and allocation samples.
const WARMUP_FRAMES: usize = 5;
/// Number of measured frames per `(grid, dirty_pct)` cell for p50/p95/p99 statistics.
const SAMPLE_FRAMES: usize = 30;
/// Counting gate restricting heap allocation stats strictly to the measured function call.
static COUNTING_ENABLED: AtomicBool = AtomicBool::new(false);
/// Total heap allocations (`alloc`, `alloc_zeroed`, `realloc`) recorded while `COUNTING_ENABLED` is true.
static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
/// Total heap bytes requested while `COUNTING_ENABLED` is true.
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

/// Global allocator wrapper counting allocations and bytes delegated to `std::alloc::System`.
struct CountingAllocator;

// SAFETY: Every method delegates directly to `std::alloc::System` with identical layouts and pointers,
// performing only lock-free relaxed atomic increments without re-entering the allocator.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING_ENABLED.load(Ordering::Relaxed) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        }
        // SAFETY: Forwarded directly to `std::alloc::System::alloc` under the caller's `GlobalAlloc` contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if COUNTING_ENABLED.load(Ordering::Relaxed) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        }
        // SAFETY: Forwarded directly to `std::alloc::System::alloc_zeroed` under the caller's contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING_ENABLED.load(Ordering::Relaxed) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        }
        // SAFETY: Forwarded directly to `std::alloc::System::realloc` under the caller's contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Forwarded directly to `std::alloc::System::dealloc` under the caller's contract.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL_ALLOCATOR: CountingAllocator = CountingAllocator;

/// Error wrapper returned by benchmark helpers without panicking.
#[derive(Debug)]
struct BenchError(String);

impl fmt::Display for BenchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<CoreError> for BenchError {
    fn from(err: CoreError) -> Self {
        Self(err.to_string())
    }
}

/// Captured timing and heap allocation metrics for one measured operation.
struct OpSample {
    elapsed_us: f64,
    alloc_count: u64,
    alloc_bytes: u64,
}

/// Runs `op` with `CountingAllocator` enabled and returns its result alongside timing and heap counters.
fn measure_allocs<T>(op: impl FnOnce() -> T) -> (T, OpSample) {
    ALLOC_COUNT.store(0, Ordering::Relaxed);
    ALLOC_BYTES.store(0, Ordering::Relaxed);
    COUNTING_ENABLED.store(true, Ordering::Release);
    let start = Instant::now();
    let value = op();
    let elapsed_us = start.elapsed().as_secs_f64() * 1_000_000.0;
    COUNTING_ENABLED.store(false, Ordering::Release);
    let alloc_count = ALLOC_COUNT.load(Ordering::Relaxed);
    let alloc_bytes = ALLOC_BYTES.load(Ordering::Relaxed);
    (
        value,
        OpSample {
            elapsed_us,
            alloc_count,
            alloc_bytes,
        },
    )
}

/// Builds a dense ANSI byte payload that writes styled non-blank glyphs across `row_count` rows.
fn build_dense_rows_payload(cols: u16, row_count: usize, variant: u8) -> Vec<u8> {
    let cols_usize = usize::from(cols);
    let mut payload = Vec::with_capacity(row_count * (cols_usize + 32));
    let marker = if variant.is_multiple_of(2) {
        b'A'
    } else {
        b'M'
    };

    for row in 0..row_count {
        let row_one_based = row + 1;
        let r = 80 + ((row * 13) % 160);
        let g = 110 + ((row * 7) % 130);
        let b = 150 + ((row * 17) % 100);
        let header = format!("\x1b[{row_one_based};1H\x1b[1;38;2;{r};{g};{b}m");
        payload.extend_from_slice(header.as_bytes());
        for col in 0..cols_usize {
            let ch = marker + ((row + col) % 12) as u8;
            payload.push(ch);
        }
        payload.extend_from_slice(b"\x1b[0m");
    }
    payload
}

/// Computes the nearest-rank percentile (`pct` in `0..=100`) from a slice of `f64` samples.
fn percentile_f64(values: &[f64], pct: usize) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let rank = (sorted.len().saturating_mul(pct)).div_ceil(100);
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

/// Computes the median of a `u64` sample slice.
fn median_u64(values: &[u64]) -> u64 {
    if values.is_empty() {
        return 0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    sorted[sorted.len() / 2]
}

/// Benchmarks `GhosttyTerminalBackend::snapshot()` and `TerminalSnapshot::clone()` for one cell.
fn bench_grid_case(cols: u16, rows: u16, dirty_pct: usize) -> Result<(), BenchError> {
    let size = TerminalSize::new(cols, rows, CELL_WIDTH_PX, CELL_HEIGHT_PX)?;
    let mut backend = GhosttyTerminalBackend::new(size)?;

    let full_init = build_dense_rows_payload(cols, usize::from(rows), 0);
    backend.feed_bytes(&full_init)?;
    let _ = backend.drain_events();
    let _ = black_box(backend.snapshot()?);

    let dirty_rows = if dirty_pct == 0 {
        0
    } else {
        (usize::from(rows) * dirty_pct).div_ceil(100).max(1)
    };
    let dirty_payload_even = build_dense_rows_payload(cols, dirty_rows, 0);
    let dirty_payload_odd = build_dense_rows_payload(cols, dirty_rows, 1);

    let mut snap_us = Vec::with_capacity(SAMPLE_FRAMES);
    let mut snap_allocs = Vec::with_capacity(SAMPLE_FRAMES);
    let mut snap_bytes = Vec::with_capacity(SAMPLE_FRAMES);

    let mut clone_us = Vec::with_capacity(SAMPLE_FRAMES);
    let mut clone_allocs = Vec::with_capacity(SAMPLE_FRAMES);
    let mut clone_bytes = Vec::with_capacity(SAMPLE_FRAMES);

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

        let (snap_res, snap_sample) = measure_allocs(|| backend.snapshot());
        let snapshot = snap_res?;
        black_box(&snapshot);

        let (cloned, clone_sample) = measure_allocs(|| snapshot.clone());
        black_box(&cloned);

        if frame >= WARMUP_FRAMES {
            snap_us.push(snap_sample.elapsed_us);
            snap_allocs.push(snap_sample.alloc_count);
            snap_bytes.push(snap_sample.alloc_bytes);

            clone_us.push(clone_sample.elapsed_us);
            clone_allocs.push(clone_sample.alloc_count);
            clone_bytes.push(clone_sample.alloc_bytes);
        }

        drop(cloned);
        drop(snapshot);
    }

    let grid_label = format!("{cols}x{rows}");
    let dirty_label = format!("{dirty_pct}%");
    println!(
        "{:<10} {:>7} {:>6} {:>10.1} {:>10.1} {:>10.1} {:>10} {:>12}",
        "snapshot",
        grid_label,
        dirty_label,
        percentile_f64(&snap_us, 50),
        percentile_f64(&snap_us, 95),
        percentile_f64(&snap_us, 99),
        median_u64(&snap_allocs),
        median_u64(&snap_bytes),
    );
    println!(
        "{:<10} {:>7} {:>6} {:>10.1} {:>10.1} {:>10.1} {:>10} {:>12}",
        "clone",
        grid_label,
        dirty_label,
        percentile_f64(&clone_us, 50),
        percentile_f64(&clone_us, 95),
        percentile_f64(&clone_us, 99),
        median_u64(&clone_allocs),
        median_u64(&clone_bytes),
    );

    Ok(())
}

/// Runs all grid-size and dirty-row benchmark scenarios.
fn run() -> Result<(), BenchError> {
    println!("=== snapshot_bench (warmup={WARMUP_FRAMES}, samples={SAMPLE_FRAMES}) ===");
    println!(
        "{:<10} {:>7} {:>6} {:>10} {:>10} {:>10} {:>10} {:>12}",
        "op", "grid", "dirty", "p50_us", "p95_us", "p99_us", "allocs", "bytes/frame"
    );

    for &(cols, rows) in &GRID_SIZES {
        for &dirty_pct in &DIRTY_PERCENTAGES {
            bench_grid_case(cols, rows, dirty_pct)?;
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
