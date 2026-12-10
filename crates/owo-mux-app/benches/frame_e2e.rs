//! End-to-end terminal frame benchmark on real Claude Code / agy captures (#373).
//!
//! Per frame: bytes → `GhosttyTerminalBackend::feed_bytes` → `snapshot_shared` → real CoreText shaping
//! (the `WindowTextSystem` of a hidden headless GPUI window) → `paint_terminal_snapshot_to_surface` paint
//! prep. Per input event: wheel (line and pixel deltas through the app's `accumulate_scroll_lines`) and
//! drag-selection (with edge autoscroll) over 10k scrollback rows, each costed up to the next terminal frame
//! being ready. Only the terminal repaints per event, as #355 scopes the notify. GPU work and GPUI's own
//! scene building (`Window::draw`) are out of scope.

mod common;
#[allow(dead_code, unused_imports)]
#[path = "../src/terminal_canvas.rs"]
mod terminal_canvas;
#[allow(dead_code, unused_imports)]
#[path = "../src/theme.rs"]
mod theme;

use std::error::Error;
use std::hint::black_box;
use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use common::{AGENT_CAPTURES, CAPTURE_FRAME_BYTES, US_PER_SEC, load_capture, percentile_f64};
use gpui::{
    Application, Bounds, Font, FontId, GlyphId, Hsla, PaintQuad, Pixels, Point, ShapedLine,
    SharedString, Size, TextRun, UnderlineStyle, WindowBounds, WindowOptions, WindowTextSystem,
    prelude::*, px, size,
};
use owo_mux_app::GhosttyTerminalBackend;
use owo_mux_app::macos_capture::set_headless_activation_policy;
use owo_mux_core::{
    SessionId, TerminalBackend, TerminalCellPoint, TerminalScroll, TerminalSize, TerminalSnapshot,
    ThemeColors, ThemePreset,
};
use terminal_canvas::{
    ShapedRowCache, SmoothScrollFrame, TERMINAL_PADDING_PX, TerminalPaintSurface,
    TerminalRenderConfig, TerminalSelectionState, accumulate_scroll_lines,
    measure_cell_width_with_config, paint_terminal_snapshot_to_surface,
    paint_terminal_snapshot_to_surface_with_overlays,
};

/// Grids measured: the default 120×40 pane and a 4K-wide 220×65 pane.
const GRIDS: [(u16, u16); 2] = [(120, 40), (220, 65)];
/// Minimum timed frames per (capture, grid); captures replay until this many frames ran.
const MIN_FRAMES: usize = 300;
/// Unmeasured frames before sampling starts.
const WARMUP_FRAMES: usize = 20;
/// Scrollback rows held before the scroll and drag scenarios start.
const SCROLLBACK_ROWS: u64 = 10_000;
/// Wheel and drag events timed per scenario; enough for 3-line wheel ticks to cross a full 120x40 scrollback.
const INPUT_EVENTS: usize = 6_400;
/// Lines one notched mouse-wheel event scrolls.
const WHEEL_LINES_PER_EVENT: f32 = 3.0;
/// One trackpad scroll event's pixel delta (what #367's harness sent at 120 Hz).
const TRACKPAD_PX_PER_EVENT: f32 = 18.0;
/// Display scale reported by the recording surface (Retina).
const SCALE_FACTOR: f32 = 2.0;
/// Session id the selection state and paint calls are keyed on.
const SESSION: SessionId = SessionId::new(1);

/// Paint-prep surface: shapes through the real `WindowTextSystem` and counts the primitives it would paint.
struct PrepSurface {
    text_system: Arc<WindowTextSystem>,
    primitives: usize,
}

impl TerminalPaintSurface for PrepSurface {
    type Line = ShapedLine;

    fn scale_factor(&self) -> f32 {
        SCALE_FACTOR
    }

    fn resolve_font(&self, font: &Font) -> FontId {
        self.text_system.resolve_font(font)
    }

    fn shape_line(
        &self,
        text: SharedString,
        font_size: Pixels,
        runs: &[TextRun],
        force_width: Option<Pixels>,
    ) -> ShapedLine {
        self.text_system
            .shape_line(text, font_size, runs, force_width)
    }

    fn paint_layer<R>(&mut self, _bounds: Bounds<Pixels>, f: impl FnOnce(&mut Self) -> R) -> R {
        f(self)
    }

    fn paint_quad(&mut self, quad: PaintQuad) {
        black_box(quad);
        self.primitives += 1;
    }

    fn paint_glyph(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: GlyphId,
        _font_size: Pixels,
        _color: Hsla,
    ) -> gpui::Result<()> {
        black_box((origin, font_id, glyph_id));
        self.primitives += 1;
        Ok(())
    }

    fn paint_emoji(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: GlyphId,
        _font_size: Pixels,
    ) -> gpui::Result<()> {
        black_box((origin, font_id, glyph_id));
        self.primitives += 1;
        Ok(())
    }

    fn paint_underline(&mut self, origin: Point<Pixels>, width: Pixels, _style: &UnderlineStyle) {
        black_box((origin, width));
        self.primitives += 1;
    }
}

/// One terminal pane: the VT engine, its shaped-row cache, and the geometry the app would paint it at.
struct Pane {
    terminal: GhosttyTerminalBackend,
    cache: ShapedRowCache<ShapedLine>,
    surface: PrepSurface,
    config: TerminalRenderConfig,
    theme: ThemeColors,
    bounds: Bounds<Pixels>,
    cell_width: Pixels,
}

impl Pane {
    /// Creates a `cols`×`rows` pane shaped by `text_system`, laid out like the app with default padding.
    fn new(
        cols: u16,
        rows: u16,
        text_system: Arc<WindowTextSystem>,
        cell_width: Pixels,
    ) -> Result<Self, Box<dyn Error>> {
        let config = TerminalRenderConfig::default();
        let line_height = config.sanitized_line_height_px();
        let bounds = Bounds::new(
            Point::new(px(0.0), px(0.0)),
            Size::new(
                cell_width * f32::from(cols) + px(2.0 * TERMINAL_PADDING_PX),
                px(line_height * f32::from(rows) + 2.0 * TERMINAL_PADDING_PX),
            ),
        );
        let cell_px = f32::from(cell_width).ceil() as u32;
        Ok(Self {
            terminal: GhosttyTerminalBackend::new(TerminalSize::new(
                cols,
                rows,
                cell_px,
                line_height.ceil() as u32,
            )?)?,
            cache: ShapedRowCache::default(),
            surface: PrepSurface {
                text_system,
                primitives: 0,
            },
            config,
            theme: ThemeColors::from_preset(ThemePreset::MonochromeDark),
            bounds,
            cell_width,
        })
    }

    /// Paints `snapshot` with `selection`'s highlight through the paint-prep surface.
    fn paint(&mut self, snapshot: &TerminalSnapshot, selection: &TerminalSelectionState) {
        let (bounds, config) = (self.bounds, self.config.clone());
        self.paint_at(bounds, &config, snapshot, selection);
    }

    /// Paints `snapshot` into `bounds` under `config` with `selection`'s highlight through the paint-prep surface.
    fn paint_at(
        &mut self,
        bounds: Bounds<Pixels>,
        config: &TerminalRenderConfig,
        snapshot: &TerminalSnapshot,
        selection: &TerminalSelectionState,
    ) {
        let colors = config.resolved_selection_colors(self.theme);
        paint_terminal_snapshot_to_surface(
            bounds,
            Some(SESSION),
            snapshot,
            self.theme,
            config,
            self.cell_width,
            true,
            selection
                .selection_for(Some(SESSION), snapshot)
                .map(|sel| (sel, colors)),
            None,
            &mut self.cache,
            &mut self.surface,
        );
    }

    /// Rows held above the viewport: from the oldest scrollback row to the viewport top.
    fn scrollback_rows(&mut self) -> Result<u64, Box<dyn Error>> {
        let scrollback = self.terminal.snapshot_shared()?.scrollback;
        Ok(scrollback.viewport_top.saturating_sub(scrollback.first_row))
    }
}

/// Metric id `frame_e2e/<grid>/<scenario>` used for filtering and `scripts/bench.sh` records.
fn metric_id(grid: &str, scenario: &str) -> String {
    format!("frame_e2e/{grid}/{scenario}")
}

/// Prints one result row (sample count, p50/p95/p99/max in µs, then `extra`) and records it.
fn report(
    scenario: &str,
    grid: &str,
    samples_us: &[f64],
    extra: &str,
) -> Result<(), Box<dyn Error>> {
    println!(
        "{scenario:<24} {grid:>7} {:>6} {:>9.1} {:>9.1} {:>9.1} {:>9.1}  {extra}",
        samples_us.len(),
        percentile_f64(samples_us, 50),
        percentile_f64(samples_us, 95),
        percentile_f64(samples_us, 99),
        percentile_f64(samples_us, 100),
    );
    common::record(&metric_id(grid, scenario), "us", samples_us)
}

/// Replays `capture` in `CAPTURE_FRAME_BYTES` frames: parse → snapshot → shape + paint prep, timed per frame.
fn bench_capture_frames(
    name: &str,
    capture: &[u8],
    (cols, rows): (u16, u16),
    text_system: &Arc<WindowTextSystem>,
    cell_width: Pixels,
) -> Result<(), Box<dyn Error>> {
    let mut pane = Pane::new(cols, rows, Arc::clone(text_system), cell_width)?;
    let no_selection = TerminalSelectionState::new(f32::from(cell_width));
    let frames_per_replay = capture.len().div_ceil(CAPTURE_FRAME_BYTES).max(1);
    let replays = (WARMUP_FRAMES + MIN_FRAMES).div_ceil(frames_per_replay);
    let mut total_us = Vec::new();
    let mut parse_us = Vec::new();
    let mut paint_us = Vec::new();
    for frame in capture
        .chunks(CAPTURE_FRAME_BYTES)
        .cycle()
        .take(replays * frames_per_replay)
    {
        let start = Instant::now();
        pane.terminal.feed_bytes(frame)?;
        black_box(pane.terminal.drain_events());
        let parsed = Instant::now();
        let snapshot = pane.terminal.snapshot_shared()?;
        let snapped = Instant::now();
        pane.paint(&snapshot, &no_selection);
        let done = Instant::now();
        total_us.push((done - start).as_secs_f64() * US_PER_SEC);
        parse_us.push((parsed - start).as_secs_f64() * US_PER_SEC);
        paint_us.push((done - snapped).as_secs_f64() * US_PER_SEC);
    }
    let timed = WARMUP_FRAMES.min(total_us.len());
    let extra = format!(
        "parse_p99={:.1} paint_p99={:.1} prims/fr={}",
        percentile_f64(&parse_us[timed..], 99),
        percentile_f64(&paint_us[timed..], 99),
        pane.surface.primitives / total_us.len().max(1),
    );
    report(name, &format!("{cols}x{rows}"), &total_us[timed..], &extra)
}

/// Fills a pane to `SCROLLBACK_ROWS` (or the app's scrollback cap) with replayed agent captures followed by colored agent-style log lines.
fn filled_pane(
    grid: (u16, u16),
    text_system: &Arc<WindowTextSystem>,
    cell_width: Pixels,
    captures: &[(&str, Vec<u8>)],
) -> Result<Pane, Box<dyn Error>> {
    let mut pane = Pane::new(grid.0, grid.1, Arc::clone(text_system), cell_width)?;
    for (_, capture) in captures {
        pane.terminal.feed_bytes(capture)?;
    }
    // Plain-screen lines; the agent TUIs redraw in place, so their captures alone add few scrollback rows.
    // Mouse tracking left on by the captures is reset, so wheel and drag act on the scrollback as in a shell.
    pane.terminal
        .feed_bytes(b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l")?;
    let mut row = 0u64;
    let mut held = pane.scrollback_rows()?;
    while held < SCROLLBACK_ROWS {
        let mut batch = String::new();
        for _ in 0..500 {
            let color = 31 + row % 6;
            batch.push_str(&format!(
                "\x1b[{color}m⏺\x1b[0m Bash(cargo test -p owo-mux-app row_{row:05}) \x1b[2m⎿ test result: ok. {} passed; 0 failed\x1b[0m\r\n",
                row % 977
            ));
            row += 1;
        }
        pane.terminal.feed_bytes(batch.as_bytes())?;
        black_box(pane.terminal.drain_events());
        let grown = pane.scrollback_rows()?;
        // The app's 10 MB scrollback cap can stop short of `SCROLLBACK_ROWS`; the report prints what it held.
        if grown <= held {
            break;
        }
        held = grown;
    }
    Ok(pane)
}

/// Times wheel events: up through the scrollback, then back down, one terminal frame per event.
fn bench_wheel(
    label: &str,
    delta_px: f32,
    pane: &mut Pane,
    grid: &str,
) -> Result<(), Box<dyn Error>> {
    let line_height = pane.config.sanitized_line_height_px();
    let selection = TerminalSelectionState::new(f32::from(pane.cell_width));
    pane.terminal.scroll_viewport(TerminalScroll::Bottom)?;
    let mut remainder = 0.0f32;
    let mut samples = Vec::with_capacity(INPUT_EVENTS);
    for event in 0..INPUT_EVENTS {
        // Positive wheel y scrolls up into scrollback; turn around halfway.
        let delta = if event < INPUT_EVENTS / 2 {
            delta_px
        } else {
            -delta_px
        };
        let start = Instant::now();
        let (lines, next) = accumulate_scroll_lines(remainder, delta, line_height);
        remainder = next;
        if lines != 0 {
            pane.terminal
                .scroll_viewport(TerminalScroll::Delta(-lines))?;
            let snapshot = pane.terminal.snapshot_shared()?;
            pane.paint(&snapshot, &selection);
        }
        samples.push(start.elapsed().as_secs_f64() * US_PER_SEC);
    }
    let held = pane.scrollback_rows()?;
    report(label, grid, &samples, &format!("scrollback_rows={held}"))
}

/// Times trackpad events as the app paints them since #407: every event repaints the grid at its pixel offset plus
/// the row it reveals, which is read from Ghostty once per whole-line step or direction change.
fn bench_wheel_smooth(pane: &mut Pane, grid: &str) -> Result<(), Box<dyn Error>> {
    let line_height = pane.config.sanitized_line_height_px();
    let selection = TerminalSelectionState::new(f32::from(pane.cell_width));
    pane.terminal.scroll_viewport(TerminalScroll::Bottom)?;
    let mut remainder = 0.0f32;
    let mut edge: Option<(bool, Option<TerminalSnapshot>)> = None;
    let mut samples = Vec::with_capacity(INPUT_EVENTS);
    for event in 0..INPUT_EVENTS {
        let delta = if event < INPUT_EVENTS / 2 {
            TRACKPAD_PX_PER_EVENT
        } else {
            -TRACKPAD_PX_PER_EVENT
        };
        let start = Instant::now();
        let (lines, next) = accumulate_scroll_lines(remainder, delta, line_height);
        remainder = next;
        if lines != 0 {
            pane.terminal
                .scroll_viewport(TerminalScroll::Delta(-lines))?;
            edge = None;
        }
        let snapshot = pane.terminal.snapshot_shared()?;
        let above = remainder > 0.0;
        if edge.as_ref().is_none_or(|(cached, _)| *cached != above) {
            edge = Some((above, pane.terminal.viewport_edge_row(above)?));
        }
        match edge.as_ref().and_then(|(_, row)| row.as_ref()) {
            Some(edge_row) if remainder != 0.0 => {
                let colors = pane.config.resolved_selection_colors(pane.theme);
                let smooth = SmoothScrollFrame {
                    offset_px: remainder,
                    edge_row,
                    edge_selection: selection
                        .selection_for(Some(SESSION), edge_row)
                        .map(|sel| (sel, colors)),
                };
                paint_terminal_snapshot_to_surface_with_overlays(
                    pane.bounds,
                    Some(SESSION),
                    &snapshot,
                    pane.theme,
                    &pane.config,
                    pane.cell_width,
                    true,
                    selection
                        .selection_for(Some(SESSION), &snapshot)
                        .map(|sel| (sel, colors)),
                    None,
                    Some(smooth),
                    None,
                    &mut pane.cache,
                    &mut pane.surface,
                );
            }
            _ => pane.paint(&snapshot, &selection),
        }
        samples.push(start.elapsed().as_secs_f64() * US_PER_SEC);
    }
    let held = pane.scrollback_rows()?;
    report(
        "wheel_pixels_smooth",
        grid,
        &samples,
        &format!("scrollback_rows={held}"),
    )
}

/// Times drag-selection events: a sweep inside the viewport, then edge autoscroll up through the scrollback.
fn bench_drag(pane: &mut Pane, grid: &str, rows: u16) -> Result<(), Box<dyn Error>> {
    let line_height = pane.config.sanitized_line_height_px();
    let mut selection = TerminalSelectionState::new(f32::from(pane.cell_width));
    selection.update_geometry_with_padding(
        pane.bounds,
        f32::from(pane.cell_width),
        line_height,
        TERMINAL_PADDING_PX,
        TERMINAL_PADDING_PX,
    );
    pane.terminal.scroll_viewport(TerminalScroll::Bottom)?;
    let mut snapshot = pane.terminal.snapshot_shared()?;
    selection.handle_left_mouse_down(
        SESSION,
        TerminalCellPoint {
            col: 4,
            row: rows / 2,
        },
        1,
        false,
        snapshot.scrollback,
    );
    let width = f32::from(pane.bounds.size.width);
    let height = f32::from(pane.bounds.size.height);

    let mut sweep = Vec::with_capacity(INPUT_EVENTS);
    for event in 0..INPUT_EVENTS {
        let t = event as f32 / INPUT_EVENTS as f32;
        let position = Point::new(px(width * ((t * 7.0).fract())), px(height * t));
        let start = Instant::now();
        if selection.handle_mouse_drag(Some(SESSION), position, true, Some(&snapshot)) {
            pane.paint(&snapshot, &selection);
        }
        sweep.push(start.elapsed().as_secs_f64() * US_PER_SEC);
    }
    report("drag_select", grid, &sweep, "")?;

    // Half a line past the autoscroll edge zone, which #401 moved inside the top padding.
    let top_edge = Point::new(px(width / 3.0), px(TERMINAL_PADDING_PX - line_height / 2.0));
    let step_lines = selection.drag_autoscroll_lines(top_edge);
    if step_lines != -1 {
        return Err(format!("drag_autoscroll expects 1 line per step, got {step_lines}").into());
    }
    let mut autoscroll = Vec::with_capacity(INPUT_EVENTS);
    for _ in 0..INPUT_EVENTS {
        let start = Instant::now();
        let lines = selection.drag_autoscroll_lines(top_edge);
        if lines != 0 {
            pane.terminal
                .scroll_viewport(TerminalScroll::Delta(lines))?;
            snapshot = pane.terminal.snapshot_shared()?;
        }
        if selection.handle_mouse_drag(Some(SESSION), top_edge, true, Some(&snapshot)) || lines != 0
        {
            pane.paint(&snapshot, &selection);
        }
        autoscroll.push(start.elapsed().as_secs_f64() * US_PER_SEC);
    }
    report("drag_autoscroll", grid, &autoscroll, "")
}

/// Runs the capture-frame scenarios, then the wheel and drag scenarios, for every grid.
fn run(text_system: &Arc<WindowTextSystem>, cell_width: Pixels) -> Result<(), Box<dyn Error>> {
    let captures = AGENT_CAPTURES
        .iter()
        .map(|&name| Ok((name, load_capture(name)?)))
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    common::init()?;

    println!(
        "=== frame_e2e (CoreText shaping, cell_width={:.2}px, frame={CAPTURE_FRAME_BYTES}B, warmup={WARMUP_FRAMES}) ===",
        f32::from(cell_width)
    );
    println!(
        "{:<24} {:>7} {:>6} {:>9} {:>9} {:>9} {:>9}",
        "scenario", "grid", "n", "p50_us", "p95_us", "p99_us", "max_us"
    );
    for &grid in &GRIDS {
        for (name, capture) in &captures {
            if common::selected(&metric_id(&format!("{}x{}", grid.0, grid.1), name)) {
                bench_capture_frames(name, capture, grid, text_system, cell_width)?;
            }
        }
    }
    for &grid in &GRIDS {
        let label = format!("{}x{}", grid.0, grid.1);
        let input_scenarios = [
            "wheel_lines",
            "wheel_pixels",
            "wheel_pixels_smooth",
            "drag_select",
            "drag_autoscroll",
        ];
        if !input_scenarios
            .iter()
            .any(|scenario| common::selected(&metric_id(&label, scenario)))
        {
            continue;
        }
        let mut pane = filled_pane(grid, text_system, cell_width, &captures)?;
        let line_height = pane.config.sanitized_line_height_px();
        bench_wheel(
            "wheel_lines",
            WHEEL_LINES_PER_EVENT * line_height,
            &mut pane,
            &label,
        )?;
        bench_wheel("wheel_pixels", TRACKPAD_PX_PER_EVENT, &mut pane, &label)?;
        bench_wheel_smooth(&mut pane, &label)?;
        bench_drag(&mut pane, &label, grid.1)?;
    }
    Ok(())
}

fn main() {
    if let Err(err) = set_headless_activation_policy() {
        eprintln!("frame_e2e failed: activation policy: {err}");
        std::process::exit(1);
    }
    Application::headless().run(|cx| {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: gpui::point(px(0.0), px(0.0)),
                size: size(px(320.0), px(200.0)),
            })),
            show: false,
            focus: false,
            ..Default::default()
        };
        let opened = cx.open_window(options, |window, cx| {
            let measured = (
                Arc::clone(window.text_system()),
                measure_cell_width_with_config(window, &TerminalRenderConfig::default()),
            );
            cx.new(|_| EmptyView(Some(measured)))
        });
        let outcome = opened
            .map_err(|err| format!("open_window: {err}"))
            .and_then(|handle| {
                handle
                    .update(cx, |view, _, _| view.0.take())
                    .map_err(|err| format!("window update: {err}"))
            })
            .and_then(|measured| measured.ok_or_else(|| "text system missing".to_string()))
            .and_then(|(text_system, cell_width)| {
                run(&text_system, cell_width).map_err(|err| err.to_string())
            });
        let code = match outcome {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("frame_e2e failed: {err}");
                1
            }
        };
        if let Err(err) = std::io::stdout().flush() {
            eprintln!("frame_e2e: stdout flush failed: {err}");
        }
        std::process::exit(code);
    });
}

/// Placeholder root view; it only carries the text system and cell width out of the window builder.
struct EmptyView(Option<(Arc<WindowTextSystem>, Pixels)>);

impl gpui::Render for EmptyView {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<Self>,
    ) -> impl IntoElement {
        gpui::Empty
    }
}
