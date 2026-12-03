//! Microbenchmark for ambient bar pixel synthesis comparing scalar per-pixel evaluation against
//! hoisted ARM64 NEON `render_ambient_frame`, single-pass `render_ambient_frame_bgra`, and
//! `render_ambient_nv12_planes` while asserting zero heap allocations per rendered frame.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::error::Error;
use std::hint::black_box;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use code_buddy_core::{
    AMBIENT_FRAME_HEIGHT, AMBIENT_FRAME_INTERVAL_MS, AMBIENT_FRAME_WIDTH, AmbientPreset,
    render_ambient_frame, render_ambient_frame_bgra, render_ambient_nv12_planes,
    render_ambient_pixel,
};
use common::{US_PER_SEC, percentile_f64};

/// Number of warm-up frames executed per preset before timing begins.
const WARMUP_ITERS: usize = 16;
/// Number of timed frames sampled per preset and path for median latency measurement.
const BENCH_ITERS: usize = 250;
/// RGBA/BGRA byte length of one `AMBIENT_FRAME_WIDTH x AMBIENT_FRAME_HEIGHT` frame.
const FRAME_BYTES: usize = AMBIENT_FRAME_WIDTH * AMBIENT_FRAME_HEIGHT * 4;
/// Luma (`Y`) byte length of one `AMBIENT_FRAME_WIDTH x AMBIENT_FRAME_HEIGHT` NV12 plane.
const NV12_Y_BYTES: usize = AMBIENT_FRAME_WIDTH * AMBIENT_FRAME_HEIGHT;
/// Interleaved chroma (`CbCr`) byte length of one `4:2:0` NV12 plane (`width * height / 2`).
const NV12_CBCR_BYTES: usize = AMBIENT_FRAME_WIDTH * (AMBIENT_FRAME_HEIGHT / 2);
/// Median percentile rank reported for timing samples.
const P50: usize = 50;

/// Global allocation counter incremented on every heap `alloc` or `realloc` call.
static HEAP_ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Counting pass-through global allocator used to assert zero heap allocations per ambient frame.
struct CountingAllocator;

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        HEAP_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        HEAP_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL_ALLOCATOR: CountingAllocator = CountingAllocator;

/// Renders a full RGBA frame using the unhoisted per-pixel scalar reference (`render_ambient_pixel`).
fn render_scalar_reference_frame(preset: AmbientPreset, phase_ms: u64, out_rgba: &mut [u8]) {
    for y in 0..AMBIENT_FRAME_HEIGHT {
        for x in 0..AMBIENT_FRAME_WIDTH {
            let px = render_ambient_pixel(
                preset,
                x,
                y,
                AMBIENT_FRAME_WIDTH,
                AMBIENT_FRAME_HEIGHT,
                phase_ms,
            );
            let off = (y * AMBIENT_FRAME_WIDTH + x) * 4;
            out_rgba[off..off + 4].copy_from_slice(&px);
        }
    }
}

/// Runs the scalar vs NEON benchmark across all 6 built-in ambient presets and enforces zero heap allocations.
fn run() -> Result<(), Box<dyn Error>> {
    println!(
        "=== ambient_bench ({}x{}, iters={BENCH_ITERS}) ===",
        AMBIENT_FRAME_WIDTH, AMBIENT_FRAME_HEIGHT
    );

    let mut rgba_buf = vec![0u8; FRAME_BYTES];
    let mut bgra_buf = vec![0u8; FRAME_BYTES];
    let mut y_plane = vec![0u8; NV12_Y_BYTES];
    let mut cbcr_plane = vec![0u8; NV12_CBCR_BYTES];
    let mut scalar_samples = Vec::with_capacity(BENCH_ITERS);
    let mut rgba_samples = Vec::with_capacity(BENCH_ITERS);
    let mut bgra_samples = Vec::with_capacity(BENCH_ITERS);
    let mut nv12_samples = Vec::with_capacity(BENCH_ITERS);
    let step_ms = u64::from(AMBIENT_FRAME_INTERVAL_MS);

    for preset in AmbientPreset::ALL {
        scalar_samples.clear();
        rgba_samples.clear();
        bgra_samples.clear();
        nv12_samples.clear();

        for iter in 0..WARMUP_ITERS {
            let phase_ms = (iter as u64).saturating_mul(step_ms);
            render_scalar_reference_frame(preset, phase_ms, &mut rgba_buf);
            let _ = render_ambient_frame(
                preset,
                AMBIENT_FRAME_WIDTH,
                AMBIENT_FRAME_HEIGHT,
                phase_ms,
                &mut rgba_buf,
            );
            let _ = render_ambient_frame_bgra(
                preset,
                AMBIENT_FRAME_WIDTH,
                AMBIENT_FRAME_HEIGHT,
                phase_ms,
                &mut bgra_buf,
            );
            let _ = render_ambient_nv12_planes(
                preset,
                AMBIENT_FRAME_WIDTH,
                AMBIENT_FRAME_HEIGHT,
                phase_ms,
                &mut y_plane,
                AMBIENT_FRAME_WIDTH,
                &mut cbcr_plane,
                AMBIENT_FRAME_WIDTH,
            );
        }

        let mut total_hot_allocs = 0usize;

        for iter in 0..BENCH_ITERS {
            let phase_ms = (iter as u64).saturating_mul(step_ms);

            let scalar_start = Instant::now();
            render_scalar_reference_frame(black_box(preset), black_box(phase_ms), &mut rgba_buf);
            black_box(&rgba_buf);
            scalar_samples.push(scalar_start.elapsed().as_secs_f64() * US_PER_SEC);

            let allocs_before = HEAP_ALLOC_COUNT.load(Ordering::Relaxed);
            let rgba_start = Instant::now();
            let written_rgba = render_ambient_frame(
                black_box(preset),
                AMBIENT_FRAME_WIDTH,
                AMBIENT_FRAME_HEIGHT,
                black_box(phase_ms),
                &mut rgba_buf,
            );
            let rgba_us = rgba_start.elapsed().as_secs_f64() * US_PER_SEC;
            let allocs_after_rgba = HEAP_ALLOC_COUNT.load(Ordering::Relaxed);
            black_box((written_rgba, &rgba_buf));
            total_hot_allocs =
                total_hot_allocs.saturating_add(allocs_after_rgba.saturating_sub(allocs_before));
            rgba_samples.push(rgba_us);

            let allocs_before = HEAP_ALLOC_COUNT.load(Ordering::Relaxed);
            let bgra_start = Instant::now();
            let written_bgra = render_ambient_frame_bgra(
                black_box(preset),
                AMBIENT_FRAME_WIDTH,
                AMBIENT_FRAME_HEIGHT,
                black_box(phase_ms),
                &mut bgra_buf,
            );
            let bgra_us = bgra_start.elapsed().as_secs_f64() * US_PER_SEC;
            let allocs_after_bgra = HEAP_ALLOC_COUNT.load(Ordering::Relaxed);
            black_box((written_bgra, &bgra_buf));
            total_hot_allocs =
                total_hot_allocs.saturating_add(allocs_after_bgra.saturating_sub(allocs_before));
            bgra_samples.push(bgra_us);

            let allocs_before = HEAP_ALLOC_COUNT.load(Ordering::Relaxed);
            let nv12_start = Instant::now();
            let nv12_res = render_ambient_nv12_planes(
                black_box(preset),
                AMBIENT_FRAME_WIDTH,
                AMBIENT_FRAME_HEIGHT,
                black_box(phase_ms),
                &mut y_plane,
                AMBIENT_FRAME_WIDTH,
                &mut cbcr_plane,
                AMBIENT_FRAME_WIDTH,
            );
            let nv12_us = nv12_start.elapsed().as_secs_f64() * US_PER_SEC;
            let allocs_after_nv12 = HEAP_ALLOC_COUNT.load(Ordering::Relaxed);
            black_box((nv12_res, &y_plane, &cbcr_plane));
            total_hot_allocs =
                total_hot_allocs.saturating_add(allocs_after_nv12.saturating_sub(allocs_before));
            nv12_samples.push(nv12_us);
        }

        if total_hot_allocs != 0 {
            return Err(format!(
                "expected 0 heap allocations per frame for {:?}, observed {total_hot_allocs}",
                preset
            )
            .into());
        }

        let scalar_p50 = percentile_f64(&scalar_samples, P50);
        let rgba_p50 = percentile_f64(&rgba_samples, P50);
        let bgra_p50 = percentile_f64(&bgra_samples, P50);
        let nv12_p50 = percentile_f64(&nv12_samples, P50);
        let speedup_rgba = scalar_p50 / rgba_p50.max(0.001);
        let speedup_nv12 = scalar_p50 / nv12_p50.max(0.001);

        println!(
            "{:<18} scalar={:>7.2} us  neon_rgba={:>6.2} us ({:>5.1}x)  neon_bgra={:>6.2} us  neon_nv12={:>6.2} us ({:>5.1}x)  allocs=0",
            preset.slug(),
            scalar_p50,
            rgba_p50,
            speedup_rgba,
            bgra_p50,
            nv12_p50,
            speedup_nv12,
        );
    }

    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("ambient_bench failed: {err}");
            ExitCode::FAILURE
        }
    }
}
