use gpui::{Context, FontWeight, MouseButton, Window, div, prelude::*, px, rgb, rgba};
use owo_mux_core::{
    DEFAULT_TERMINAL_FONT_FAMILY, DebugBenchmarkMetric, DebugHudSnapshot, FRAME_TIME_GOOD_MAX_MS,
    FRAME_TIME_GRAPH_CEILING_MS, FRAME_TIME_WARN_MAX_MS, FrameTimeTier, ThemeColors, format_bytes,
    frame_time_tier,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::simple_tooltip_builder;
use crate::theme::AMBIENT_SLIVER_HEIGHT_PX;

/// Alpha channel for the translucent F3 Debug HUD outer backdrop (`92%` opacity).
const DEBUG_HUD_BG_ALPHA: u32 = 0xEA;
/// Alpha channel for the inner frame-time graph well (`88%` opacity).
const DEBUG_HUD_GRAPH_BG_ALPHA: u32 = 0xE0;
/// Alpha channel for the translucent F3 Debug HUD border (`80%` opacity).
const DEBUG_HUD_BORDER_ALPHA: u32 = 0xCC;
/// Faint horizontal guide line (`#22C55E` at 45% opacity) marking the `8.3 ms` (120 Hz) budget.
const DEBUG_HUD_GUIDE_GOOD_RGBA: u32 = 0x22C5_5E73;
/// Faint horizontal guide line (`#F59E0B` at 55% opacity) marking the `16.6 ms` (60 Hz) budget.
const DEBUG_HUD_GUIDE_WARN_RGBA: u32 = 0xF59E_0B8C;

/// Derives theme-aware `(panel_bg_rgba, graph_bg_rgba, border_rgba)` for the F3 Debug HUD
/// so dark and light themes both preserve `>= 4.5:1` text readability.
pub(crate) const fn debug_hud_surface_rgba(colors: ThemeColors) -> (u32, u32, u32) {
    (
        (colors.bg_panel << 8) | DEBUG_HUD_BG_ALPHA,
        (colors.bg_surface << 8) | DEBUG_HUD_GRAPH_BG_ALPHA,
        (colors.border_subtle << 8) | DEBUG_HUD_BORDER_ALPHA,
    )
}
/// Logical corner inset in pixels from the center Terminal viewport edges.
const DEBUG_HUD_EDGE_INSET_PX: f32 = 8.0;
/// Maximum logical width in pixels of the top-left Minecraft F3 telemetry block.
const DEBUG_HUD_LEFT_MAX_WIDTH_PX: f32 = 540.0;
/// Fixed logical width in pixels of the top-right frame-time graph and benchmark card.
const DEBUG_HUD_RIGHT_WIDTH_PX: f32 = 336.0;
/// Inner bar plot height in logical pixels inside the frame-time graph.
const DEBUG_HUD_GRAPH_PLOT_HEIGHT_PX: f32 = 46.0;
/// Outer container height in logical pixels for the frame-time graph well.
const DEBUG_HUD_GRAPH_BOX_HEIGHT_PX: f32 = 52.0;
/// Monospace font size in logical pixels for primary F3 telemetry lines.
const DEBUG_HUD_FONT_SIZE_PX: f32 = 11.0;
/// Monospace line height in logical pixels for primary F3 telemetry lines.
const DEBUG_HUD_LINE_HEIGHT_PX: f32 = 15.0;
/// Compact monospace font size in logical pixels for benchmark rows and graph axis labels (`10.5 px` compact floor).
const DEBUG_HUD_COMPACT_FONT_PX: f32 = 10.5;
/// Compact monospace line height in logical pixels for benchmark rows.
const DEBUG_HUD_COMPACT_LINE_HEIGHT_PX: f32 = 14.0;
/// Maximum character count displayed for the active Session title inside the F3 overlay.
const DEBUG_HUD_MAX_TITLE_CHARS: usize = 28;

/// Maps a `FrameTimeTier` to its semantic RGB color from `ThemeColors`.
pub(crate) const fn debug_hud_tier_color(tier: FrameTimeTier, colors: ThemeColors) -> u32 {
    match tier {
        FrameTimeTier::Good => colors.status_running,
        FrameTimeTier::Warn => colors.context_warn,
        FrameTimeTier::Slow => colors.status_error,
    }
}

/// Computes the vertical top offset in logical pixels placing the F3 HUD below the Ambient bar when visible.
pub(crate) const fn debug_hud_top_offset_px(ambient_visible: bool) -> f32 {
    if ambient_visible {
        AMBIENT_SLIVER_HEIGHT_PX + DEBUG_HUD_EDGE_INSET_PX
    } else {
        DEBUG_HUD_EDGE_INSET_PX
    }
}

/// Computes the bottom-relative pixel offset for a horizontal frame-budget guide line inside the bar chart.
pub(crate) fn debug_hud_guide_bottom_px(threshold_ms: f32) -> f32 {
    let ratio = (threshold_ms / FRAME_TIME_GRAPH_CEILING_MS).clamp(0.0, 1.0);
    (ratio * DEBUG_HUD_GRAPH_PLOT_HEIGHT_PX).round()
}

/// Truncates `text` cleanly at a Unicode scalar boundary with an ellipsis if it exceeds `max_chars`.
fn compact_hud_label(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

/// Formats the Session line: title, Host, and the remote RTT and echo p50/p90 when known.
pub(crate) fn format_debug_hud_session_line(snapshot: &DebugHudSnapshot) -> String {
    let session_title =
        compact_hud_label(&snapshot.active_session_title, DEBUG_HUD_MAX_TITLE_CHARS);
    let mut line = format!(
        "Session: {session_title} · Host: {}",
        snapshot.active_host_label
    );
    if let Some(rtt_ms) = snapshot.remote_latency_ms {
        line.push_str(&format!(" · RTT: {rtt_ms}ms"));
    }
    if let Some(echo) = snapshot.echo_latency {
        line.push_str(&format!(
            " · Echo p50/p90: {}/{}ms ({})",
            echo.p50.as_millis(),
            echo.p90.as_millis(),
            echo.sample_count
        ));
    }
    line
}

/// Formats the optional active-Host CPU / RAM / Disk telemetry line when a `SystemMetricsSnapshot` is available.
pub(crate) fn format_debug_hud_host_metrics_line(snapshot: &DebugHudSnapshot) -> Option<String> {
    let mut parts: Vec<String> = Vec::with_capacity(3);
    if let Some(cpu) = snapshot.host_cpu_percent.filter(|val| val.is_finite()) {
        parts.push(format!("CPU {cpu:.1}%"));
    }
    if let (Some(used), Some(total)) = (snapshot.host_ram_used_bytes, snapshot.host_ram_total_bytes)
    {
        parts.push(format!(
            "RAM {}/{}",
            format_bytes(used),
            format_bytes(total)
        ));
    }
    if let (Some(used), Some(total)) = (
        snapshot.host_disk_used_bytes,
        snapshot.host_disk_total_bytes,
    ) {
        parts.push(format!(
            "Disk {}/{}",
            format_bytes(used),
            format_bytes(total)
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!("Host: {}", parts.join(" · ")))
    }
}

/// Formats the optional 1-line runtime error summary when `error_count > 0`.
pub(crate) fn format_debug_hud_error_line(snapshot: &DebugHudSnapshot) -> Option<String> {
    if snapshot.error_count == 0 {
        return None;
    }
    match snapshot.latest_error.as_deref() {
        Some(latest) if !latest.trim().is_empty() => Some(format!(
            "Errors: {} — {}",
            snapshot.error_count,
            compact_hud_label(latest.trim(), 72)
        )),
        _ => Some(format!("Errors: {}", snapshot.error_count)),
    }
}

/// Renders one compact benchmark result row with a crisp `PASS` / `WARN` indicator.
fn render_benchmark_metric_row(
    metric: &DebugBenchmarkMetric,
    colors: ThemeColors,
) -> impl IntoElement {
    let (badge_label, badge_color) = if metric.passed {
        ("PASS", colors.status_running)
    } else {
        ("WARN", colors.status_error)
    };
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_1p5()
        .text_size(px(DEBUG_HUD_COMPACT_FONT_PX))
        .line_height(px(DEBUG_HUD_COMPACT_LINE_HEIGHT_PX))
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(rgb(colors.text_secondary))
                .child(metric.name.clone()),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_color(rgb(colors.text_primary))
                        .child(metric.value_label.clone()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(rgb(badge_color))
                        .bg(rgba(debug_hud_surface_rgba(colors).1))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(badge_color))
                        .child(badge_label),
                ),
        )
}

/// Renders the top-left Minecraft F3-style translucent monospace telemetry overlay.
pub(crate) fn render_debug_hud_left_overlay(
    snapshot: &DebugHudSnapshot,
    ambient_visible: bool,
    colors: ThemeColors,
    _window: &mut Window,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let top_px = debug_hud_top_offset_px(ambient_visible);
    let s = &snapshot.frame_summary;
    let fps_tier = if s.sample_count == 0 {
        FrameTimeTier::Good
    } else {
        frame_time_tier(s.avg_ms)
    };
    let fps_color = debug_hud_tier_color(fps_tier, colors);
    let frame_line = if s.sample_count == 0 {
        "FPS: --  frame: collecting samples (0/120)".to_string()
    } else {
        format!(
            "FPS: {:.0}  frame: {:.2}ms (min {:.2} / avg {:.2} / p95 {:.2} / p99 {:.2})",
            s.fps, s.last_ms, s.min_ms, s.avg_ms, s.p95_ms, s.p99_ms
        )
    };

    let terminal_line = format!(
        "Terminal: {}x{} · sessions: {} · PTY: {:.1} KB/s · VT: {}us",
        snapshot.grid_cols,
        snapshot.grid_rows,
        snapshot.active_sessions_count,
        snapshot.pty_throughput_kb_s,
        snapshot.last_vt_parse_us
    );

    let session_line = format_debug_hud_session_line(snapshot);

    let ambient_desc = if snapshot.ambient_hz > 0 {
        format!(
            "{} ({}Hz)",
            snapshot.ambient_preset_label, snapshot.ambient_hz
        )
    } else {
        "Off (0Hz)".to_string()
    };
    let subsystems_line = format!(
        "Stage: {} · Ambient: {} · Drawer: {}",
        snapshot.center_stage_kind, ambient_desc, snapshot.right_drawer_plugin
    );
    let host_metrics_line = format_debug_hud_host_metrics_line(snapshot);
    let error_line = format_debug_hud_error_line(snapshot);

    let (hud_bg_rgba, _hud_graph_bg_rgba, hud_border_rgba) = debug_hud_surface_rgba(colors);

    div()
        .id("debug-hud-left")
        .absolute()
        .top(px(top_px))
        .left(px(DEBUG_HUD_EDGE_INSET_PX))
        .max_w(px(DEBUG_HUD_LEFT_MAX_WIDTH_PX))
        .px_2p5()
        .py_1p5()
        .rounded_sm()
        .bg(rgba(hud_bg_rgba))
        .border_1()
        .border_color(rgba(hud_border_rgba))
        .font_family(DEFAULT_TERMINAL_FONT_FAMILY)
        .text_size(px(DEBUG_HUD_FONT_SIZE_PX))
        .line_height(px(DEBUG_HUD_LINE_HEIGHT_PX))
        .flex()
        .flex_col()
        .gap_0p5()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_shell, _, _window, cx| {
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .whitespace_nowrap()
                        .child(
                            div()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(colors.context_warn))
                                .child("OwO Mux Debug HUD (F3)"),
                        )
                        .child(
                            div()
                                .text_color(rgb(colors.text_muted))
                                .child(format!("v{} · Debug Mode", env!("CARGO_PKG_VERSION"))),
                        ),
                )
                .child(
                    div()
                        .id("debug-hud-close-btn")
                        .flex_shrink_0()
                        .px_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(rgba(hud_border_rgba))
                        .cursor_pointer()
                        .text_size(px(DEBUG_HUD_COMPACT_FONT_PX))
                        .text_color(rgb(colors.text_secondary))
                        .hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .text_color(rgb(colors.text_primary))
                        })
                        .tooltip(simple_tooltip_builder("Close Debug HUD (F3)", colors))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.set_debug_hud_open(false, cx);
                            }),
                        )
                        .child("×"),
                ),
        )
        .child(
            div()
                .whitespace_nowrap()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(fps_color))
                .child(frame_line),
        )
        .child(
            div()
                .whitespace_nowrap()
                .text_color(rgb(colors.text_primary))
                .child(terminal_line),
        )
        .child(
            div()
                .whitespace_nowrap()
                .text_color(rgb(colors.text_secondary))
                .child(session_line),
        )
        .child(
            div()
                .whitespace_nowrap()
                .text_color(rgb(colors.text_secondary))
                .child(subsystems_line),
        )
        .when_some(host_metrics_line, |el, line| {
            el.child(
                div()
                    .whitespace_nowrap()
                    .text_color(rgb(colors.text_muted))
                    .child(line),
            )
        })
        .when_some(error_line, |el, line| {
            el.child(
                div()
                    .whitespace_nowrap()
                    .text_color(rgb(colors.status_error))
                    .child(line),
            )
        })
}

/// Renders the top-right Minecraft F3-style live frame-time bar chart and interactive Benchmark card.
pub(crate) fn render_debug_hud_right_overlay(
    snapshot: &DebugHudSnapshot,
    ambient_visible: bool,
    colors: ThemeColors,
    _window: &mut Window,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let top_px = debug_hud_top_offset_px(ambient_visible);
    let good_guide_bottom = debug_hud_guide_bottom_px(FRAME_TIME_GOOD_MAX_MS);
    let warn_guide_bottom = debug_hud_guide_bottom_px(FRAME_TIME_WARN_MAX_MS);

    let mut bars_row = div()
        .relative()
        .w_full()
        .h(px(DEBUG_HUD_GRAPH_PLOT_HEIGHT_PX))
        .flex()
        .flex_row()
        .items_end()
        .gap(px(1.0));

    if snapshot.recent_bars.is_empty() {
        bars_row = bars_row.justify_center().items_center().child(
            div()
                .text_size(px(DEBUG_HUD_COMPACT_FONT_PX))
                .text_color(rgb(colors.text_muted))
                .child("Collecting frame timings…"),
        );
    } else {
        for bar in &snapshot.recent_bars {
            let bar_height_px = (bar.normalized_height * DEBUG_HUD_GRAPH_PLOT_HEIGHT_PX).max(2.0);
            let bar_color = debug_hud_tier_color(bar.tier, colors);
            bars_row = bars_row.child(
                div()
                    .flex_1()
                    .min_w(px(2.0))
                    .h(px(bar_height_px))
                    .bg(rgb(bar_color)),
            );
        }
    }

    let (hud_bg_rgba, hud_graph_bg_rgba, hud_border_rgba) = debug_hud_surface_rgba(colors);
    let graph_well = div()
        .relative()
        .w_full()
        .h(px(DEBUG_HUD_GRAPH_BOX_HEIGHT_PX))
        .px_1()
        .py(px(3.0))
        .rounded_sm()
        .bg(rgba(hud_graph_bg_rgba))
        .border_1()
        .border_color(rgba(hud_border_rgba))
        .overflow_hidden()
        .child(bars_row)
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(good_guide_bottom + 3.0))
                .h(px(1.0))
                .bg(rgba(DEBUG_HUD_GUIDE_GOOD_RGBA)),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(warn_guide_bottom + 3.0))
                .h(px(1.0))
                .bg(rgba(DEBUG_HUD_GUIDE_WARN_RGBA)),
        );

    let bench_btn_label = if snapshot.benchmark_running {
        "Running…"
    } else {
        "Run Bench"
    };
    let bench_summary_label = snapshot
        .latest_benchmark
        .as_ref()
        .map(|report| format!("({:.1}ms)", report.total_elapsed_ms));

    let mut bench_body = div().w_full().min_w_0().flex().flex_col().gap_0p5();
    if let Some(report) = &snapshot.latest_benchmark {
        for metric in &report.results {
            bench_body = bench_body.child(render_benchmark_metric_row(metric, colors));
        }
    } else {
        bench_body = bench_body.child(
            div()
                .text_size(px(DEBUG_HUD_COMPACT_FONT_PX))
                .line_height(px(DEBUG_HUD_COMPACT_LINE_HEIGHT_PX))
                .text_color(rgb(colors.text_muted))
                .child("Click Run Bench or ⌘K -> Run Performance Benchmark"),
        );
    }

    div()
        .id("debug-hud-right")
        .absolute()
        .top(px(top_px))
        .right(px(DEBUG_HUD_EDGE_INSET_PX))
        .w(px(DEBUG_HUD_RIGHT_WIDTH_PX))
        .px_2p5()
        .py_1p5()
        .rounded_sm()
        .bg(rgba(hud_bg_rgba))
        .border_1()
        .border_color(rgba(hud_border_rgba))
        .font_family(DEFAULT_TERMINAL_FONT_FAMILY)
        .text_size(px(DEBUG_HUD_COMPACT_FONT_PX))
        .line_height(px(DEBUG_HUD_COMPACT_LINE_HEIGHT_PX))
        .flex()
        .flex_col()
        .gap_1p5()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_shell, _, _window, cx| {
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .whitespace_nowrap()
                        .child(format!("Frame Graph ({}f)", snapshot.recent_bars.len())),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .whitespace_nowrap()
                        .child(div().text_color(rgb(colors.status_running)).child("8.3ms"))
                        .child(div().text_color(rgb(colors.text_muted)).child("/"))
                        .child(div().text_color(rgb(colors.context_warn)).child("16.6ms")),
                ),
        )
        .child(graph_well)
        .child(
            div()
                .w_full()
                .pt_0p5()
                .border_t_1()
                .border_color(rgba(hud_border_rgba))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .whitespace_nowrap()
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(colors.text_primary))
                                        .child("Benchmarks"),
                                )
                                .when_some(bench_summary_label, |el, label| {
                                    el.child(div().text_color(rgb(colors.text_muted)).child(label))
                                }),
                        )
                        .child(
                            div()
                                .id("debug-hud-run-bench-btn")
                                .flex_shrink_0()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .border_1()
                                .border_color(rgb(crate::theme::contrasting_accent_ui(
                                    colors,
                                    colors.bg_surface,
                                )))
                                .bg(rgb(colors.bg_surface))
                                .cursor_pointer()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(crate::theme::contrasting_accent_fg(
                                    colors,
                                    colors.bg_surface,
                                )))
                                .hover(|style| {
                                    style
                                        .bg(rgb(colors.bg_surface_hover))
                                        .border_color(rgb(colors.border_accent))
                                })
                                .tooltip(simple_tooltip_builder(
                                    "Run 4-workload core benchmark suite (< 80 ms)",
                                    colors,
                                ))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        cx.stop_propagation();
                                        shell.trigger_debug_benchmark(cx);
                                    }),
                                )
                                .child(bench_btn_label),
                        ),
                )
                .child(bench_body),
        )
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{
        DebugHudSnapshot, EchoLatencySummary, FRAME_TIME_GOOD_MAX_MS, FRAME_TIME_WARN_MAX_MS,
        FrameTimeTier, FrameTimingSummary, ThemeColors, ThemePreset,
    };

    use super::{
        DEBUG_HUD_EDGE_INSET_PX, debug_hud_guide_bottom_px, debug_hud_surface_rgba,
        debug_hud_tier_color, debug_hud_top_offset_px, format_debug_hud_error_line,
        format_debug_hud_host_metrics_line, format_debug_hud_session_line,
    };
    use crate::theme::AMBIENT_SLIVER_HEIGHT_PX;

    #[test]
    fn debug_hud_offsets_tier_colors_and_host_metrics_formatting_match_contract() {
        assert_eq!(debug_hud_top_offset_px(false), DEBUG_HUD_EDGE_INSET_PX);
        assert_eq!(
            debug_hud_top_offset_px(true),
            AMBIENT_SLIVER_HEIGHT_PX + DEBUG_HUD_EDGE_INSET_PX
        );

        let colors = ThemeColors::from_preset(ThemePreset::Midnight);
        assert_eq!(
            debug_hud_tier_color(FrameTimeTier::Good, colors),
            colors.status_running
        );
        assert_eq!(
            debug_hud_tier_color(FrameTimeTier::Warn, colors),
            colors.context_warn
        );
        assert_eq!(
            debug_hud_tier_color(FrameTimeTier::Slow, colors),
            colors.status_error
        );

        let good_px = debug_hud_guide_bottom_px(FRAME_TIME_GOOD_MAX_MS);
        let warn_px = debug_hud_guide_bottom_px(FRAME_TIME_WARN_MAX_MS);
        assert!(good_px > 0.0 && warn_px > good_px);

        let snapshot = DebugHudSnapshot {
            frame_summary: FrameTimingSummary::default(),
            recent_bars: Vec::new(),
            active_session_title: "shell".into(),
            active_host_label: "Local".into(),
            pty_throughput_kb_s: 0.0,
            last_vt_parse_us: 0,
            grid_cols: 120,
            grid_rows: 36,
            active_sessions_count: 1,
            remote_latency_ms: None,
            echo_latency: None,
            ambient_preset_label: "Harmonic Ribbons".into(),
            ambient_hz: 24,
            center_stage_kind: "Terminal".into(),
            right_drawer_plugin: "Tickets".into(),
            host_cpu_percent: Some(24.5),
            host_ram_used_bytes: Some(8 * 1024 * 1024 * 1024),
            host_ram_total_bytes: Some(16 * 1024 * 1024 * 1024),
            host_disk_used_bytes: None,
            host_disk_total_bytes: None,
            benchmark_running: false,
            latest_benchmark: None,
            error_count: 0,
            latest_error: None,
        };
        assert_eq!(format_debug_hud_error_line(&snapshot), None);
        let with_errors = DebugHudSnapshot {
            error_count: 3,
            latest_error: Some("ssh connection refused".into()),
            ..snapshot.clone()
        };
        assert_eq!(
            format_debug_hud_error_line(&with_errors).as_deref(),
            Some("Errors: 3 — ssh connection refused")
        );
        let line = format_debug_hud_host_metrics_line(&snapshot);
        assert!(
            line.as_deref()
                .is_some_and(|text| { text.contains("CPU 24.5%") && text.contains("RAM") })
        );

        assert_eq!(
            format_debug_hud_session_line(&snapshot),
            "Session: shell · Host: Local"
        );
        let remote = DebugHudSnapshot {
            active_host_label: "devbox".into(),
            remote_latency_ms: Some(31),
            echo_latency: Some(EchoLatencySummary {
                sample_count: 12,
                p50: std::time::Duration::from_micros(42_400),
                p90: std::time::Duration::from_millis(88),
            }),
            ..snapshot
        };
        assert_eq!(
            format_debug_hud_session_line(&remote),
            "Session: shell · Host: devbox · RTT: 31ms · Echo p50/p90: 42/88ms (12)"
        );
    }

    #[test]
    fn debug_hud_surface_preserves_wcag_aa_contrast_across_all_nine_presets() {
        for preset in owo_mux_core::ThemePreset::ALL {
            let colors = ThemeColors::from_preset(preset);
            let (panel_bg_rgba, graph_bg_rgba, _border_rgba) = debug_hud_surface_rgba(colors);
            let panel_bg_rgb = panel_bg_rgba >> 8;
            let graph_bg_rgb = graph_bg_rgba >> 8;
            let primary_ratio = crate::theme::wcag_contrast_ratio(
                crate::theme::rgb_from_u32(colors.text_primary),
                crate::theme::rgb_from_u32(panel_bg_rgb),
            );
            assert!(
                primary_ratio >= 4.5,
                "{preset:?} Debug HUD text_primary contrast {primary_ratio:.2}:1 < 4.5:1"
            );
            let bench_fg = crate::theme::contrasting_accent_fg(colors, graph_bg_rgb);
            let bench_ratio = crate::theme::wcag_contrast_ratio(
                crate::theme::rgb_from_u32(bench_fg),
                crate::theme::rgb_from_u32(graph_bg_rgb),
            );
            assert!(
                bench_ratio >= 4.5,
                "{preset:?} Debug HUD Run Bench contrast {bench_ratio:.2}:1 < 4.5:1"
            );
        }
    }
}
