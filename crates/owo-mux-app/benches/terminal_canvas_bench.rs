//! Microbenchmark for `terminal_canvas` two-pass single-layer Metal batching, L1 ASCII Direct-Glyph
//! lookup, blank-span trimming, and cached coalesced background spans on sparse and dense `220x65`
//! snapshots with a global counting allocator.

mod common;
#[allow(dead_code, unused_imports)]
#[path = "../src/terminal_canvas.rs"]
mod terminal_canvas;
#[allow(dead_code, unused_imports)]
#[path = "../src/theme.rs"]
mod theme;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::error::Error;
use std::hint::black_box;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, compiler_fence};
use std::time::Instant;

use common::{MIN_SAMPLES, US_PER_SEC, WARMUP_ITERS, percentile_f64};
use gpui::{
    Bounds, Font, FontId, FontStyle, FontWeight, Hsla, PaintQuad, Pixels, Point, SharedString,
    Size, TextRun, UnderlineStyle, px,
};
use owo_mux_core::{
    CellGlyph, CellSemanticContent, SessionId, TerminalCell, TerminalCellStyle, TerminalCursor,
    TerminalPalette, TerminalRgb, TerminalRowMeta, TerminalSnapshot, ThemeColors, ThemePreset,
};
use terminal_canvas::{
    ASCII_DIRECT_GLYPH_COUNT, ShapedRowCache, ShapedSegmentLine, TERMINAL_FONT_SIZE_PX,
    TERMINAL_LINE_HEIGHT_PX, TerminalPaintSurface, TerminalRenderConfig,
    paint_terminal_snapshot_to_surface,
};

/// Benchmark viewport width in columns (`220` matches a 4K wide cockpit terminal).
const BENCH_COLS: u16 = 220;
/// Benchmark viewport height in rows (`65` matches a 4K tall cockpit terminal).
const BENCH_ROWS: u16 = 65;
/// Logical monospace cell advance width used by the synthetic paint surface.
const BENCH_CELL_WIDTH_PX: f32 = 8.0;
/// Canvas pixel width comfortably enclosing `220` columns plus padding.
const BENCH_CANVAS_WIDTH_PX: f32 = 1_900.0;
/// Canvas pixel height comfortably enclosing `65` rows plus padding.
const BENCH_CANVAS_HEIGHT_PX: f32 = 1_400.0;
/// Synthetic Retina display scale factor passed to the paint surface.
const BENCH_SCALE_FACTOR: f32 = 2.0;
/// Synthetic font ascent returned by the mock shaping surface.
const BENCH_ASCENT_PX: f32 = 10.0;
/// Synthetic font descent returned by the mock shaping surface.
const BENCH_DESCENT_PX: f32 = 3.0;
/// Number of visible columns populated per row in the sparse `220x65` scenario (~18% occupancy).
const SPARSE_OCCUPIED_COLS: usize = 40;
/// Stride of Unicode/wide fallback rows in the mixed `220x65` scenario (~15% fallback rows).
const MIXED_FALLBACK_ROW_STRIDE: usize = 7;
/// Stride of rows carrying explicit syntax background quads in dense scenarios.
const DENSE_BG_ROW_STRIDE: usize = 3;
/// Stride of rows carrying coalesced underline spans in dense scenarios.
const DENSE_UNDERLINE_ROW_STRIDE: usize = 5;
/// Number of unmeasured warmup frames before collecting timing samples.
const WARMUP_FRAMES: usize = WARMUP_ITERS;
/// Number of timed frames collected per benchmark case for `p50`/`p95`/`p99`.
const SAMPLE_FRAMES: usize = MIN_SAMPLES;
/// Percentage denominator used when mapping dirty percentages to row counts.
const PERCENT_DENOM: usize = 100;
/// 50th percentile rank reported for frame latency.
const P50: usize = 50;
/// 95th percentile rank reported for frame latency.
const P95: usize = 95;
/// 99th percentile rank reported for frame latency.
const P99: usize = 99;
/// Printable ASCII alphabet base byte (`'!'`) cycled when generating synthetic glyphs.
const PRINTABLE_ASCII_BASE: u8 = b'!';
/// Column stride for synthetic blank word gaps in sparse rows.
const SPARSE_WORD_GAP_STRIDE: usize = 9;
/// Column stride for synthetic blank word gaps in dense rows.
const DENSE_WORD_GAP_STRIDE: usize = 11;
/// Row stride for bold rows in the sparse ASCII scenario.
const SPARSE_BOLD_ROW_STRIDE: usize = 8;
/// Column span for synthetic underlined runs in dense rows.
const DENSE_UNDERLINE_COL_RANGE: std::ops::Range<usize> = 10..60;
/// Synthetic RGB channel bases, strides, and moduli for varied 24-bit syntax colors in dense rows.
const DENSE_FG_RED_BASE: usize = 80;
/// Red channel row stride.
const DENSE_FG_RED_STRIDE: usize = 13;
/// Red channel modulus keeping RGB components within `u8`.
const DENSE_FG_RED_MOD: usize = 160;
/// Green channel base value.
const DENSE_FG_GREEN_BASE: usize = 110;
/// Green channel column stride.
const DENSE_FG_GREEN_STRIDE: usize = 3;
/// Green channel modulus keeping RGB components within `u8`.
const DENSE_FG_GREEN_MOD: usize = 120;
/// Blue channel base value.
const DENSE_FG_BLUE_BASE: usize = 150;
/// Blue channel modulus keeping RGB components within `u8`.
const DENSE_FG_BLUE_MOD: usize = 90;

/// Counting gate restricting heap allocation stats strictly to the dedicated counting pass.
static COUNTING_ENABLED: AtomicBool = AtomicBool::new(false);
/// Total heap allocations recorded while `COUNTING_ENABLED` is true.
static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
/// Total heap bytes allocated while `COUNTING_ENABLED` is true.
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

/// Global allocator wrapper counting heap allocations delegated to `std::alloc::System`.
struct CountingAllocator;

// SAFETY: Every method delegates directly to `std::alloc::System` with identical layouts and pointers,
// performing only lock-free atomic increments without re-entering the allocator.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Forwarded directly to `std::alloc::System::alloc` under the caller's contract.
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

/// RAII guard resetting `COUNTING_ENABLED` on drop so panics or early returns never leak counting state.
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
    fn finish(self) -> (u64, u64) {
        COUNTING_ENABLED.store(false, Ordering::Release);
        compiler_fence(Ordering::SeqCst);
        (
            ALLOC_COUNT.load(Ordering::Relaxed),
            ALLOC_BYTES.load(Ordering::Relaxed),
        )
    }
}

impl Drop for CountingGuard {
    fn drop(&mut self) {
        COUNTING_ENABLED.store(false, Ordering::Release);
    }
}

/// Positioned glyph stored inside `BenchShapedLine`.
struct BenchGlyph {
    /// Resolved font identifier for this glyph.
    font_id: FontId,
    /// Synthetic glyph identifier (Unicode scalar value).
    id: u32,
    /// Horizontal/vertical offset relative to segment origin.
    position: Point<Pixels>,
    /// UTF-8 byte index inside `BenchShapedLine::text`.
    index: usize,
    /// Whether this glyph paints via `paint_emoji`.
    is_emoji: bool,
}

/// Lightweight deterministic `ShapedSegmentLine` simulating GPUI's `ShapedLine` allocation profile.
struct BenchShapedLine {
    /// Shaped UTF-8 segment text.
    text: SharedString,
    /// Logical font size used to shape this segment.
    font_size: Pixels,
    /// Synthetic font ascent in logical pixels.
    ascent: Pixels,
    /// Synthetic font descent in logical pixels.
    descent: Pixels,
    /// Positioned glyphs produced by `BenchSurface::shape_line`.
    glyphs: Vec<BenchGlyph>,
}

impl ShapedSegmentLine for BenchShapedLine {
    type Glyph = u32;

    fn text(&self) -> &str {
        &self.text
    }

    fn font_size(&self) -> Pixels {
        self.font_size
    }

    fn ascent(&self) -> Pixels {
        self.ascent
    }

    fn descent(&self) -> Pixels {
        self.descent
    }

    fn for_each_glyph(&self, mut f: impl FnMut(FontId, u32, Point<Pixels>, usize, bool)) {
        for glyph in &self.glyphs {
            f(
                glyph.font_id,
                glyph.id,
                glyph.position,
                glyph.index,
                glyph.is_emoji,
            );
        }
    }
}

/// Counting `TerminalPaintSurface` recording exact Metal layer, shaping, glyph, quad, and underline counts.
struct BenchSurface {
    /// Total `paint_layer` calls executed during the current frame.
    layers: usize,
    /// Total `shape_line` calls executed during the current frame.
    shape_calls: Cell<usize>,
    /// Total `paint_quad` calls executed during the current frame.
    quads: usize,
    /// Total `paint_glyph` calls executed during the current frame.
    glyphs: usize,
    /// Total `paint_emoji` calls executed during the current frame.
    emojis: usize,
    /// Total `paint_underline` calls executed during the current frame.
    underlines: usize,
    /// Anti-DCE accumulator folded from emitted primitive coordinates and IDs.
    sink: u64,
}

impl BenchSurface {
    /// Creates a zeroed benchmark paint surface.
    fn new() -> Self {
        Self {
            layers: 0,
            shape_calls: Cell::new(0),
            quads: 0,
            glyphs: 0,
            emojis: 0,
            underlines: 0,
            sink: 0,
        }
    }

    /// Resets per-frame counters while preserving `sink` accumulator against dead-code elimination.
    fn reset_counters(&mut self) {
        self.layers = 0;
        self.shape_calls.set(0);
        self.quads = 0;
        self.glyphs = 0;
        self.emojis = 0;
        self.underlines = 0;
    }
}

impl TerminalPaintSurface for BenchSurface {
    type Line = BenchShapedLine;

    fn scale_factor(&self) -> f32 {
        BENCH_SCALE_FACTOR
    }

    fn resolve_font(&self, font: &Font) -> FontId {
        let bold = font.weight == FontWeight::BOLD;
        let italic = font.style == FontStyle::Italic;
        FontId(1 + (((bold as usize) << 1) | (italic as usize)))
    }

    fn shape_line(
        &self,
        text: SharedString,
        font_size: Pixels,
        runs: &[TextRun],
        force_width: Option<Pixels>,
    ) -> BenchShapedLine {
        self.shape_calls.set(self.shape_calls.get() + 1);
        let font_id = runs
            .first()
            .map_or(FontId(1), |run| self.resolve_font(&run.font));
        let advance = force_width.unwrap_or(px(BENCH_CELL_WIDTH_PX));
        let mut glyphs = Vec::with_capacity(text.len());
        for (col_idx, (byte_idx, ch)) in text.char_indices().enumerate() {
            glyphs.push(BenchGlyph {
                font_id,
                id: ch as u32,
                position: Point::new(advance * (col_idx as f32), px(0.0)),
                index: byte_idx,
                is_emoji: ch == '🚀',
            });
        }
        BenchShapedLine {
            text,
            font_size,
            ascent: px(BENCH_ASCENT_PX),
            descent: px(BENCH_DESCENT_PX),
            glyphs,
        }
    }

    fn paint_layer<R>(&mut self, _bounds: Bounds<Pixels>, f: impl FnOnce(&mut Self) -> R) -> R {
        self.layers += 1;
        f(self)
    }

    fn paint_quad(&mut self, quad: PaintQuad) {
        self.quads += 1;
        self.sink = self
            .sink
            .wrapping_add(f32::from(quad.bounds.origin.x).to_bits() as u64);
    }

    fn paint_glyph(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: u32,
        _font_size: Pixels,
        _color: Hsla,
    ) -> gpui::Result<()> {
        self.glyphs += 1;
        self.sink = self.sink.wrapping_add(
            (font_id.0 as u64) ^ (glyph_id as u64) ^ (f32::from(origin.x).to_bits() as u64),
        );
        Ok(())
    }

    fn paint_emoji(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: u32,
        _font_size: Pixels,
    ) -> gpui::Result<()> {
        self.emojis += 1;
        self.sink = self.sink.wrapping_add(
            (font_id.0 as u64) ^ (glyph_id as u64) ^ (f32::from(origin.x).to_bits() as u64),
        );
        Ok(())
    }

    fn paint_underline(&mut self, origin: Point<Pixels>, width: Pixels, _style: &UnderlineStyle) {
        self.underlines += 1;
        self.sink = self.sink.wrapping_add(
            (f32::from(origin.x).to_bits() as u64) ^ (f32::from(width).to_bits() as u64),
        );
    }
}

/// Builds a sparse `220x65` pure-ASCII snapshot (~40 occupied cols/row, ~180 trailing blanks/row).
fn build_sparse_ascii_snapshot() -> TerminalSnapshot {
    let cols = usize::from(BENCH_COLS);
    let rows = usize::from(BENCH_ROWS);
    let mut cells = vec![TerminalCell::blank(); cols * rows];
    let mut row_meta = Vec::with_capacity(rows);
    for row_index in 0..rows {
        let base = row_index * cols;
        for col_index in 0..SPARSE_OCCUPIED_COLS {
            if col_index % SPARSE_WORD_GAP_STRIDE == SPARSE_WORD_GAP_STRIDE - 1 {
                continue;
            }
            let ch = char::from(
                PRINTABLE_ASCII_BASE + ((row_index + col_index) % ASCII_DIRECT_GLYPH_COUNT) as u8,
            );
            let style = TerminalCellStyle {
                fg: Some(TerminalRgb {
                    r: 0xC0,
                    g: 0xD0,
                    b: 0xE0,
                }),
                bold: row_index.is_multiple_of(SPARSE_BOLD_ROW_STRIDE),
                ..TerminalCellStyle::default()
            };
            if let Some(cell) = cells.get_mut(base + col_index) {
                *cell = TerminalCell::from_char(ch, style, 1);
            }
        }
        row_meta.push(TerminalRowMeta {
            row_id: [1, (row_index + 1) as u64],
            row_generation: 1,
            wrapped: false,
            has_bg_or_inverse: false,
            has_graphemes: false,
        });
    }
    TerminalSnapshot {
        cols: BENCH_COLS,
        rows: BENCH_ROWS,
        cells,
        row_meta,
        graphemes: Vec::new(),
        cursor: TerminalCursor::new(12, BENCH_ROWS - 1, true),
        palette: TerminalPalette::default(),
        scrollback: Default::default(),
    }
}

/// Builds a dense `220x65` pure-ASCII snapshot with syntax colors, bold/italic, bg quads, and underlines.
fn build_dense_ascii_snapshot() -> TerminalSnapshot {
    let cols = usize::from(BENCH_COLS);
    let rows = usize::from(BENCH_ROWS);
    let mut cells = vec![TerminalCell::blank(); cols * rows];
    let mut row_meta = Vec::with_capacity(rows);
    for row_index in 0..rows {
        let base = row_index * cols;
        let has_bg = row_index.is_multiple_of(DENSE_BG_ROW_STRIDE);
        let has_underline = row_index.is_multiple_of(DENSE_UNDERLINE_ROW_STRIDE);
        let bg = has_bg.then_some(TerminalRgb {
            r: 0x1E,
            g: 0x24,
            b: 0x32,
        });
        for col_index in 0..cols {
            let Some(cell) = cells.get_mut(base + col_index) else {
                continue;
            };
            if col_index % DENSE_WORD_GAP_STRIDE == DENSE_WORD_GAP_STRIDE - 1 {
                *cell = TerminalCell {
                    glyph: CellGlyph::EMPTY,
                    style: TerminalCellStyle {
                        bg,
                        ..TerminalCellStyle::default()
                    },
                    display_width: 1,
                    semantic_content: CellSemanticContent::Output,
                };
                continue;
            }
            let ch = char::from(
                PRINTABLE_ASCII_BASE
                    + ((row_index * 7 + col_index) % ASCII_DIRECT_GLYPH_COUNT) as u8,
            );
            let style = TerminalCellStyle {
                fg: Some(TerminalRgb {
                    r: (DENSE_FG_RED_BASE + ((row_index * DENSE_FG_RED_STRIDE) % DENSE_FG_RED_MOD))
                        as u8,
                    g: (DENSE_FG_GREEN_BASE
                        + ((col_index * DENSE_FG_GREEN_STRIDE) % DENSE_FG_GREEN_MOD))
                        as u8,
                    b: (DENSE_FG_BLUE_BASE + ((row_index + col_index) % DENSE_FG_BLUE_MOD)) as u8,
                }),
                bg,
                bold: (col_index / 20).is_multiple_of(2),
                italic: (col_index / 40).is_multiple_of(3),
                underline: has_underline && DENSE_UNDERLINE_COL_RANGE.contains(&col_index),
                ..TerminalCellStyle::default()
            };
            *cell = TerminalCell::from_char(ch, style, 1);
        }
        row_meta.push(TerminalRowMeta {
            row_id: [2, (row_index + 1) as u64],
            row_generation: 1,
            wrapped: false,
            has_bg_or_inverse: has_bg,
            has_graphemes: false,
        });
    }
    TerminalSnapshot {
        cols: BENCH_COLS,
        rows: BENCH_ROWS,
        cells,
        row_meta,
        graphemes: Vec::new(),
        cursor: TerminalCursor::new(40, BENCH_ROWS - 1, true),
        palette: TerminalPalette::default(),
        scrollback: Default::default(),
    }
}

/// Builds a mixed `220x65` snapshot (~85% pure ASCII rows, ~15% Unicode/wide/emoji rows with trailing blanks).
fn build_mixed_unicode_snapshot() -> TerminalSnapshot {
    let mut snapshot = build_sparse_ascii_snapshot();
    let cols = usize::from(BENCH_COLS);
    let rows = usize::from(BENCH_ROWS);
    let style = TerminalCellStyle {
        fg: Some(TerminalRgb {
            r: 0xA0,
            g: 0xE0,
            b: 0xB0,
        }),
        ..TerminalCellStyle::default()
    };
    for row_index in (0..rows).step_by(MIXED_FALLBACK_ROW_STRIDE) {
        let base = row_index * cols;
        if let Some(cell) = snapshot.cells.get_mut(base) {
            *cell = TerminalCell::from_char('❯', style, 1);
        }
        if let Some(cell) = snapshot.cells.get_mut(base + 2) {
            *cell = TerminalCell::from_char('世', style, 2);
        }
        if let Some(cell) = snapshot.cells.get_mut(base + 3) {
            *cell = TerminalCell {
                glyph: CellGlyph::EMPTY,
                style,
                display_width: 0,
                semantic_content: CellSemanticContent::Output,
            };
        }
        if let Some(cell) = snapshot.cells.get_mut(base + 5) {
            *cell = TerminalCell::from_char('🚀', style, 2);
        }
        if let Some(cell) = snapshot.cells.get_mut(base + 6) {
            *cell = TerminalCell {
                glyph: CellGlyph::EMPTY,
                style,
                display_width: 0,
                semantic_content: CellSemanticContent::Output,
            };
        }
        if let Some(meta) = snapshot.row_meta.get_mut(row_index) {
            meta.row_id = [3, (row_index + 1) as u64];
        }
    }
    snapshot
}

/// Runs one `(label, dirty_pct)` scenario and prints latency percentiles, heap allocations, and paint call counts.
fn bench_scenario(
    label: &str,
    mut snapshot: TerminalSnapshot,
    dirty_pct: usize,
) -> Result<(), Box<dyn Error>> {
    let bounds = Bounds::new(
        Point::new(px(0.0), px(0.0)),
        Size::new(px(BENCH_CANVAS_WIDTH_PX), px(BENCH_CANVAS_HEIGHT_PX)),
    );
    let theme = ThemeColors::from_preset(ThemePreset::MonochromeDark);
    let render_config = TerminalRenderConfig {
        font_size_px: TERMINAL_FONT_SIZE_PX,
        line_height_px: TERMINAL_LINE_HEIGHT_PX,
        ..TerminalRenderConfig::default()
    };
    let cell_width = px(BENCH_CELL_WIDTH_PX);
    let dirty_rows = if dirty_pct == 0 {
        0
    } else {
        (usize::from(BENCH_ROWS) * dirty_pct)
            .div_ceil(PERCENT_DENOM)
            .max(1)
            .min(usize::from(BENCH_ROWS))
    };

    let mut cache = ShapedRowCache::<BenchShapedLine>::default();
    let mut surface = BenchSurface::new();

    paint_terminal_snapshot_to_surface(
        bounds,
        Some(SessionId::new(1)),
        &snapshot,
        theme,
        &render_config,
        cell_width,
        true,
        None,
        None,
        &mut cache,
        &mut surface,
    );

    let mut samples_us = Vec::with_capacity(SAMPLE_FRAMES);
    for frame in 0..(WARMUP_FRAMES + SAMPLE_FRAMES) {
        for meta in snapshot.row_meta.iter_mut().take(dirty_rows) {
            meta.row_generation = meta.row_generation.wrapping_add(1);
        }
        surface.reset_counters();
        let start = Instant::now();
        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SessionId::new(1)),
            &snapshot,
            theme,
            &render_config,
            cell_width,
            true,
            None,
            None,
            &mut cache,
            &mut surface,
        );
        let elapsed_us = start.elapsed().as_secs_f64() * US_PER_SEC;
        black_box(surface.sink);
        if frame >= WARMUP_FRAMES {
            samples_us.push(elapsed_us);
        }
    }

    for meta in snapshot.row_meta.iter_mut().take(dirty_rows) {
        meta.row_generation = meta.row_generation.wrapping_add(1);
    }
    surface.reset_counters();
    let guard = CountingGuard::start();
    paint_terminal_snapshot_to_surface(
        bounds,
        Some(SessionId::new(1)),
        &snapshot,
        theme,
        &render_config,
        cell_width,
        true,
        None,
        None,
        &mut cache,
        &mut surface,
    );
    let (allocs, alloc_bytes) = guard.finish();
    black_box(surface.sink);

    println!(
        "{:<22} {:>5}% {:>8.1} {:>8.1} {:>8.1} {:>7} {:>10} {:>6} {:>6} {:>7} {:>5} {:>4}",
        label,
        dirty_pct,
        percentile_f64(&samples_us, P50),
        percentile_f64(&samples_us, P95),
        percentile_f64(&samples_us, P99),
        allocs,
        alloc_bytes,
        surface.layers,
        surface.shape_calls.get(),
        surface.glyphs + surface.emojis,
        surface.quads,
        surface.underlines,
    );
    common::record(
        &format!("terminal_canvas_bench/{label}/dirty{dirty_pct}"),
        "us",
        &samples_us,
    )
}

/// Runs all sparse, dense, and mixed `220x65` terminal canvas benchmark scenarios.
fn run() -> Result<(), Box<dyn Error>> {
    common::init()?;
    println!(
        "=== terminal_canvas_bench ({BENCH_COLS}x{BENCH_ROWS}, warmup={WARMUP_FRAMES}, samples={SAMPLE_FRAMES}) ==="
    );
    println!(
        "{:<22} {:>6} {:>8} {:>8} {:>8} {:>7} {:>10} {:>6} {:>6} {:>7} {:>5} {:>4}",
        "scenario",
        "dirty",
        "p50_us",
        "p95_us",
        "p99_us",
        "allocs",
        "bytes/fr",
        "layers",
        "shapes",
        "glyphs",
        "quads",
        "ul"
    );

    for &dirty_pct in &[0usize, 5, 100] {
        if common::selected(&format!(
            "terminal_canvas_bench/sparse_ascii_220x65/dirty{dirty_pct}"
        )) {
            bench_scenario(
                "sparse_ascii_220x65",
                build_sparse_ascii_snapshot(),
                dirty_pct,
            )?;
        }
    }
    for &dirty_pct in &[0usize, 5, 100] {
        if common::selected(&format!(
            "terminal_canvas_bench/dense_ascii_220x65/dirty{dirty_pct}"
        )) {
            bench_scenario(
                "dense_ascii_220x65",
                build_dense_ascii_snapshot(),
                dirty_pct,
            )?;
        }
    }
    for &dirty_pct in &[0usize, 5, 100] {
        if common::selected(&format!(
            "terminal_canvas_bench/mixed_unicode_220x65/dirty{dirty_pct}"
        )) {
            bench_scenario(
                "mixed_unicode_220x65",
                build_mixed_unicode_snapshot(),
                dirty_pct,
            )?;
        }
    }

    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("terminal_canvas_bench failed: {err}");
            ExitCode::FAILURE
        }
    }
}
