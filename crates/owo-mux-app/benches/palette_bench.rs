//! Microbenchmark for `rank_palette_items` across 10,000 workspace paths,
//! reporting `p50_us`, `p95_us`, and exact heap allocations per keystroke.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::error::Error;
use std::hint::black_box;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering, compiler_fence};
use std::time::Instant;

use common::{MIN_SAMPLES, US_PER_SEC, WARMUP_ITERS, percentile_f64};
use owo_mux_core::{
    DEFAULT_MAX_PALETTE_RESULTS, HostId, PaletteActionKind, PaletteCategory, PaletteItem,
    PaletteItemKind, SessionId, SessionStatus, ThemePreset, rank_palette_items,
};

/// Number of synthetic workspace file entries populated into the Command Palette benchmark corpus.
const WORKSPACE_FILE_COUNT: usize = 10_000;
/// Number of timed passes collected per query to compute `p50_us` and `p95_us`.
const MEASURE_ITERS: usize = MIN_SAMPLES;
/// Median percentile rank reported for query latency.
const P50: usize = 50;
/// 95th percentile rank reported for query latency.
const P95: usize = 95;
/// Workspace root directory placeholder used across synthetic file items (`MUX-02`).
const BENCH_WORKSPACE_ROOT: &str = "/workspace/repo";
/// Number of non-file items (Session + Actions) prepended to the benchmark corpus.
const EXTRA_NON_FILE_ITEMS: usize = 3;
/// Stride distributing file extensions across generated synthetic paths.
const EXTENSION_STRIDE: usize = 7;
/// Number of synthetic files grouped into each shard subdirectory.
const FILES_PER_SHARD: usize = 50;

/// Toggle enabling allocation counting only during dedicated alloc-measurement passes.
static TRACK_ALLOCS: AtomicBool = AtomicBool::new(false);
/// Total heap allocations (`alloc` + `alloc_zeroed` + `realloc`) observed while `TRACK_ALLOCS` is active.
static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Zero-dependency delegating global allocator that counts heap allocations when enabled.
struct CountingAllocator;

/// Safety: delegates every allocation operation directly to `std::alloc::System` with unchanged layout/pointer contracts.
unsafe impl GlobalAlloc for CountingAllocator {
    /// Delegates to `System::alloc` and increments `ALLOC_COUNT` when tracking is enabled.
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() && TRACK_ALLOCS.load(Ordering::Acquire) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        ptr
    }

    /// Delegates to `System::alloc_zeroed` so zero-initialized buffers match system `calloc` behavior.
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() && TRACK_ALLOCS.load(Ordering::Acquire) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        ptr
    }

    /// Delegates deallocation directly to `System::dealloc`.
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    /// Delegates reallocation directly to `System::realloc` and increments `ALLOC_COUNT` when tracking is enabled.
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() && TRACK_ALLOCS.load(Ordering::Acquire) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        new_ptr
    }
}

/// Global allocator installation for exact per-keystroke heap allocation counting.
#[global_allocator]
static GLOBAL_ALLOC: CountingAllocator = CountingAllocator;

/// Summary metrics for one `rank_palette_items` query scenario.
struct PaletteQueryMetrics {
    /// Number of returned ranked items (capped at `DEFAULT_MAX_PALETTE_RESULTS`).
    returned: usize,
    /// Median keystroke ranking latency in microseconds.
    p50_us: f64,
    /// 95th percentile keystroke ranking latency in microseconds.
    p95_us: f64,
    /// Exact heap allocation count performed inside one `rank_palette_items` call.
    allocs_per_keystroke: usize,
    /// Raw timed keystroke ranking latencies in microseconds.
    samples_us: Vec<f64>,
}

/// Builds a deterministic 10,000-file + Sessions + Actions Command Palette corpus using generic paths.
fn build_palette_corpus() -> Vec<PaletteItem> {
    /// Synthetic top-level source directories modeled after a multi-crate workspace.
    const TOP_DIRS: [&str; 6] = [
        "crates/core/src",
        "crates/app/src/panels",
        "crates/app/src/render",
        "packages/web/src/components",
        "services/worker/src/handlers",
        "tests/integration/fixtures",
    ];
    /// Synthetic feature sub-modules combined with `TOP_DIRS`.
    const SUB_MODULES: [&str; 10] = [
        "auth",
        "billing",
        "cache",
        "editor",
        "layout",
        "network",
        "runtime",
        "search",
        "storage",
        "telemetry",
    ];
    /// Synthetic file stems combined with numeric indices.
    const STEMS: [&str; 10] = [
        "controller",
        "dispatch",
        "engine",
        "formatter",
        "index",
        "parser",
        "pipeline",
        "registry",
        "scanner",
        "state",
    ];
    /// Synthetic file extensions distributed across the corpus.
    const EXTENSIONS: [&str; 5] = ["rs", "ts", "tsx", "toml", "md"];

    let host_id = HostId::new("local");
    let mut items = Vec::with_capacity(WORKSPACE_FILE_COUNT + EXTRA_NON_FILE_ITEMS);

    items.push(PaletteItem {
        id: "session:1".into(),
        category: PaletteCategory::Session,
        title: "repo main".into(),
        subtitle: "local · working · /workspace/repo".into(),
        keywords: "local workstation".into(),
        shortcut: None,
        default_priority: 0,
        kind: PaletteItemKind::Session {
            session_id: SessionId::new(1),
            status: SessionStatus::Running,
            is_active: true,
        },
    });
    items.push(PaletteItem {
        id: "action:new-session".into(),
        category: PaletteCategory::Action,
        title: "New Session".into(),
        subtitle: "Quick Action".into(),
        keywords: "spawn terminal".into(),
        shortcut: Some("⌘N"),
        default_priority: 0,
        kind: PaletteItemKind::Action(PaletteActionKind::NewSession),
    });
    items.push(PaletteItem {
        id: "action:theme-nord".into(),
        category: PaletteCategory::Action,
        title: "Theme: Nord".into(),
        subtitle: "Appearance".into(),
        keywords: "color theme nord".into(),
        shortcut: None,
        default_priority: 1,
        kind: PaletteItemKind::Action(PaletteActionKind::SetTheme(ThemePreset::Nord)),
    });

    let pinned_paths = [
        "crates/owo-mux-core/src/palette.rs",
        "crates/owo-mux-core/src/artifact_discovery.rs",
        "crates/owo-mux-app/src/panels/sidebar.rs",
        "crates/owo-mux-app/src/panels/command_palette.rs",
        "docs/design/breathing_moiré.md",
    ];
    for (idx, rel) in pinned_paths.iter().enumerate() {
        items.push(PaletteItem {
            id: format!("file:local:{rel}"),
            category: PaletteCategory::File,
            title: (*rel).to_string(),
            subtitle: "local · repo".into(),
            keywords: "file local".into(),
            shortcut: None,
            default_priority: u32::try_from(idx).unwrap_or(u32::MAX),
            kind: PaletteItemKind::File {
                host_id: host_id.clone(),
                root_dir: BENCH_WORKSPACE_ROOT.into(),
                relative_path: (*rel).to_string(),
                is_remote: false,
            },
        });
    }

    let remaining_files = WORKSPACE_FILE_COUNT.saturating_sub(pinned_paths.len());
    for idx in 0..remaining_files {
        let dir = TOP_DIRS[idx % TOP_DIRS.len()];
        let sub = SUB_MODULES[(idx / TOP_DIRS.len()) % SUB_MODULES.len()];
        let stem = STEMS[(idx / (TOP_DIRS.len() * SUB_MODULES.len())) % STEMS.len()];
        let ext = EXTENSIONS[(idx / EXTENSION_STRIDE) % EXTENSIONS.len()];
        let shard = idx / FILES_PER_SHARD;
        let rel = format!("{dir}/{sub}/shard_{shard:03}/{stem}_{idx:04}.{ext}");
        items.push(PaletteItem {
            id: format!("file:local:{rel}"),
            category: PaletteCategory::File,
            title: rel.clone(),
            subtitle: "local · repo".into(),
            keywords: "file local".into(),
            shortcut: None,
            default_priority: u32::try_from(idx + pinned_paths.len()).unwrap_or(u32::MAX),
            kind: PaletteItemKind::File {
                host_id: host_id.clone(),
                root_dir: BENCH_WORKSPACE_ROOT.into(),
                relative_path: rel,
                is_remote: false,
            },
        });
    }

    items
}

/// Benchmarks `rank_palette_items` latency and exact heap allocation count for one `query`.
fn bench_query(items: &[PaletteItem], query: &str) -> PaletteQueryMetrics {
    let mut returned = 0usize;
    for _ in 0..WARMUP_ITERS {
        let ranked = rank_palette_items(
            black_box(query),
            black_box(items),
            DEFAULT_MAX_PALETTE_RESULTS,
        );
        returned = ranked.len();
        black_box(ranked);
    }

    let mut samples_us = Vec::with_capacity(MEASURE_ITERS);
    for _ in 0..MEASURE_ITERS {
        let start = Instant::now();
        let ranked = rank_palette_items(
            black_box(query),
            black_box(items),
            DEFAULT_MAX_PALETTE_RESULTS,
        );
        let elapsed_us = start.elapsed().as_secs_f64() * US_PER_SEC;
        returned = ranked.len();
        black_box(ranked);
        samples_us.push(elapsed_us);
    }

    ALLOC_COUNT.store(0, Ordering::Release);
    TRACK_ALLOCS.store(true, Ordering::Release);
    compiler_fence(Ordering::SeqCst);
    let ranked = rank_palette_items(
        black_box(query),
        black_box(items),
        DEFAULT_MAX_PALETTE_RESULTS,
    );
    compiler_fence(Ordering::SeqCst);
    TRACK_ALLOCS.store(false, Ordering::Release);
    let allocs_per_keystroke = ALLOC_COUNT.load(Ordering::Acquire);
    black_box(ranked);

    PaletteQueryMetrics {
        returned,
        p50_us: percentile_f64(&samples_us, P50),
        p95_us: percentile_f64(&samples_us, P95),
        allocs_per_keystroke,
        samples_us,
    }
}

/// Runs all 10,000-file Command Palette benchmark scenarios and prints a tabular summary.
fn run() -> Result<(), Box<dyn Error>> {
    common::init()?;
    let items = build_palette_corpus();
    let queries = [
        "p",
        "pal",
        "palette",
        "core pal rs",
        "s: repo",
        "t: 102",
        "a: audit",
        "> nord",
        "zzzznomatch",
        "moiré",
    ];

    println!(
        "=== palette_bench ({} items, warmup={WARMUP_ITERS}, iters={MEASURE_ITERS}) ===",
        items.len()
    );
    println!(
        "{:<16} {:>8} {:>10} {:>10} {:>18}",
        "query", "results", "p50_us", "p95_us", "allocs/keystroke"
    );

    for query in queries {
        let id = format!("palette_bench/{}", query.replace(' ', "_"));
        if !common::selected(&id) {
            continue;
        }
        let metrics = bench_query(&items, query);
        println!(
            "{:<16} {:>8} {:>10.1} {:>10.1} {:>18}",
            query, metrics.returned, metrics.p50_us, metrics.p95_us, metrics.allocs_per_keystroke,
        );
        common::record(&id, "us", &metrics.samples_us)?;
    }

    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("palette_bench failed: {err}");
            ExitCode::FAILURE
        }
    }
}
