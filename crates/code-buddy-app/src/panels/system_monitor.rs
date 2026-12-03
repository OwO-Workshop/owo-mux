use std::collections::BTreeMap;

use code_buddy_core::{
    CpuTicksSample, HostConnectionStatus, HostId, KeepAliveSummary, LoadLevel,
    SystemMetricsSnapshot, ThemeColors, UsageCacheState, classify_load_level, format_bytes,
    format_duration_compact, usage_percent,
};
use gpui::{
    AnyElement, Context, FontWeight, MouseButton, SharedString, div, prelude::*, px, relative, rgb,
    rgba,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::command_palette::PALETTE_BACKDROP_RGBA;

/// Maximum logical width of the System Monitor modal card (920 px fits a 2-column dashboard comfortably).
const MONITOR_MAX_WIDTH_PX: f32 = 920.0;
/// Minimum logical width of the System Monitor modal card on narrow windows.
const MONITOR_MIN_WIDTH_PX: f32 = 420.0;
/// Absolute floor width when the window is narrower than `MONITOR_MIN_WIDTH_PX`.
const MONITOR_FLOOR_WIDTH_PX: f32 = 240.0;
/// Maximum logical height of the System Monitor modal card.
const MONITOR_MAX_HEIGHT_PX: f32 = 680.0;
/// Minimum logical height of the System Monitor modal card on short windows.
const MONITOR_MIN_HEIGHT_PX: f32 = 280.0;
/// Absolute floor height when the window is shorter than `MONITOR_MIN_HEIGHT_PX`.
const MONITOR_FLOOR_HEIGHT_PX: f32 = 180.0;
/// Outer horizontal/vertical margin reserved around the centered System Monitor modal.
const MONITOR_EDGE_MARGIN_PX: f32 = 32.0;
/// Top offset in logical pixels positioning the centered System Monitor card below the window top edge.
const MONITOR_TOP_OFFSET_PX: f32 = 44.0;
/// Height in logical pixels of horizontal gauge bar tracks inside CPU, Memory, Storage, and Agent Usage cards.
const MONITOR_GAUGE_HEIGHT_PX: f32 = 8.0;
/// Height in logical pixels of compact per-core CPU and per-process RSS bar tracks.
const MONITOR_MINI_BAR_HEIGHT_PX: f32 = 6.0;
/// Diameter in logical pixels of the Host connection status indicator dot in Host selector pills.
const MONITOR_HOST_DOT_PX: f32 = 7.0;
/// Visual amplification factor applied to per-process RSS percentage bars (matching `system-tui`'s `p * 3.0`).
const PROCESS_BAR_SCALE_FACTOR: f32 = 3.0;
/// Logical core count above which per-core CPU rows split into a 2-column grid to keep height compact.
const TWO_COLUMN_CORE_THRESHOLD: usize = 8;

/// Live UI state for the open `⌘⇧M` multi-Host System Monitor modal.
pub(crate) struct SystemMonitorState {
    /// Currently selected Host whose live metrics are displayed and polled.
    selected_host_id: HostId,
    /// Latest collected metrics snapshot per Host so switching tabs shows immediate context.
    snapshots_by_host: BTreeMap<HostId, SystemMetricsSnapshot>,
    /// Latest collection error message per Host, cleared on the next successful poll.
    errors_by_host: BTreeMap<HostId, String>,
    /// Previous raw CPU tick sample per Host used to compute zero-sleep CPU deltas on subsequent polls.
    last_ticks_by_host: BTreeMap<HostId, CpuTicksSample>,
    /// `true` while a metrics collection request for `selected_host_id` is currently in flight.
    loading: bool,
}

impl SystemMonitorState {
    /// Creates an open System Monitor modal targeting `initial_host_id`.
    pub(crate) fn new(initial_host_id: HostId) -> Self {
        Self {
            selected_host_id: initial_host_id,
            snapshots_by_host: BTreeMap::new(),
            errors_by_host: BTreeMap::new(),
            last_ticks_by_host: BTreeMap::new(),
            loading: true,
        }
    }

    /// Returns the currently selected Host ID.
    pub(crate) fn selected_host_id(&self) -> &HostId {
        &self.selected_host_id
    }

    /// Switches the selected Host ID, marking loading active and returning `true` when the selection changed.
    pub(crate) fn select_host(&mut self, host_id: HostId) -> bool {
        if self.selected_host_id == host_id {
            return false;
        }
        self.selected_host_id = host_id;
        self.loading = true;
        true
    }

    /// Returns the previously recorded per-core CPU ticks for `host_id`, if any.
    pub(crate) fn last_cpu_ticks(&self, host_id: &HostId) -> Option<CpuTicksSample> {
        self.last_ticks_by_host.get(host_id).cloned()
    }

    /// Records a freshly collected snapshot for its Host, clearing any prior error for that Host.
    pub(crate) fn apply_snapshot(&mut self, snapshot: SystemMetricsSnapshot) {
        let host_id = snapshot.host_id.clone();
        if let Some(ticks) = snapshot.raw_cpu_ticks.clone() {
            self.last_ticks_by_host.insert(host_id.clone(), ticks);
        }
        self.errors_by_host.remove(&host_id);
        self.snapshots_by_host.insert(host_id.clone(), snapshot);
        if self.selected_host_id == host_id {
            self.loading = false;
        }
    }

    /// Records a non-fatal collection error for `host_id` without discarding the last good snapshot.
    pub(crate) fn apply_error(&mut self, host_id: HostId, error: String) {
        self.errors_by_host.insert(host_id.clone(), error);
        if self.selected_host_id == host_id {
            self.loading = false;
        }
    }

    /// Returns the latest snapshot cached for the currently selected Host, if any.
    pub(crate) fn selected_snapshot(&self) -> Option<&SystemMetricsSnapshot> {
        self.snapshots_by_host.get(&self.selected_host_id)
    }

    /// Returns the latest error recorded for the currently selected Host, if any.
    pub(crate) fn selected_error(&self) -> Option<&str> {
        self.errors_by_host
            .get(&self.selected_host_id)
            .map(String::as_str)
    }

    /// Returns `true` while an initial or switched-Host poll is in flight.
    pub(crate) const fn is_loading(&self) -> bool {
        self.loading
    }

    /// Cycles the selected Host forward (`delta = 1`) or backward (`delta = -1`) across `host_ids`.
    pub(crate) fn cycle_host(&mut self, host_ids: &[HostId], forward: bool) -> bool {
        if host_ids.len() <= 1 {
            return false;
        }
        let current_idx = host_ids
            .iter()
            .position(|id| id == &self.selected_host_id)
            .unwrap_or(0);
        let next_idx = if forward {
            (current_idx + 1) % host_ids.len()
        } else if current_idx == 0 {
            host_ids.len() - 1
        } else {
            current_idx - 1
        };
        self.select_host(host_ids[next_idx].clone())
    }
}

/// Summary of one registered Host displayed in the System Monitor Host selector pill bar.
pub(crate) struct MonitorHostPill {
    /// Stable Host identifier.
    pub(crate) id: HostId,
    /// Human-readable Host display label.
    pub(crate) label: String,
    /// Live transport connection status for the Host dot color.
    pub(crate) connection_status: HostConnectionStatus,
}

/// Bundled render inputs passed to `render_system_monitor_modal`.
pub(crate) struct SystemMonitorRenderProps<'a> {
    /// Current modal state and cached per-Host telemetry snapshots.
    pub(crate) state: &'a SystemMonitorState,
    /// Ordered list of all registered OwO Mux Hosts (local + remote SSH).
    pub(crate) hosts: &'a [MonitorHostPill],
    /// Live Keep Alive status summary for the modal header and Keep Alive card.
    pub(crate) keep_alive_summary: &'a KeepAliveSummary,
    /// Elapsed seconds since the active Keep Alive assertion was acquired, or `None` when disabled.
    pub(crate) keep_alive_awake_secs: Option<u64>,
    /// Current cockpit viewport width in logical pixels.
    pub(crate) viewport_width_px: f32,
    /// Current cockpit viewport height in logical pixels.
    pub(crate) viewport_height_px: f32,
}

/// Computes clamped `(width_px, max_height_px)` for the System Monitor modal inside the viewport.
pub(crate) fn compute_system_monitor_dimensions(
    viewport_width_px: f32,
    viewport_height_px: f32,
) -> (f32, f32) {
    let available_width = (viewport_width_px - 2.0 * MONITOR_EDGE_MARGIN_PX).max(0.0);
    let width = if available_width < MONITOR_MIN_WIDTH_PX {
        available_width.max(MONITOR_FLOOR_WIDTH_PX)
    } else {
        available_width.clamp(MONITOR_MIN_WIDTH_PX, MONITOR_MAX_WIDTH_PX)
    };

    let available_height =
        (viewport_height_px - MONITOR_TOP_OFFSET_PX - MONITOR_EDGE_MARGIN_PX).max(0.0);
    let max_height = if available_height < MONITOR_MIN_HEIGHT_PX {
        available_height.max(MONITOR_FLOOR_HEIGHT_PX)
    } else {
        available_height.clamp(MONITOR_MIN_HEIGHT_PX, MONITOR_MAX_HEIGHT_PX)
    };
    (width, max_height)
}

/// Maps a semantic `LoadLevel` (`<60%`, `<85%`, `>=85%`) to its green/yellow/red `ThemeColors` hex value.
pub(crate) const fn load_level_color(level: LoadLevel, colors: ThemeColors) -> u32 {
    match level {
        LoadLevel::Normal => colors.status_running,
        LoadLevel::Elevated => colors.context_warn,
        LoadLevel::Critical => colors.status_error,
    }
}

/// Maps `HostConnectionStatus` to a subtle status indicator color for Host selector pills.
const fn host_status_dot_color(status: &HostConnectionStatus, colors: ThemeColors) -> u32 {
    match status {
        HostConnectionStatus::Local => colors.border_accent,
        HostConnectionStatus::Connected => colors.status_running,
        HostConnectionStatus::Connecting | HostConnectionStatus::Reconnecting { .. } => {
            colors.context_warn
        }
        HostConnectionStatus::Disconnected => colors.status_stopped,
    }
}

/// Renders a horizontal progress gauge bar with a clamped fractional fill colored by `fill_color`.
fn render_gauge_bar(
    percent: f32,
    height_px: f32,
    fill_color: u32,
    colors: ThemeColors,
) -> AnyElement {
    let clamped_ratio = if percent.is_finite() {
        (percent / 100.0).clamp(0.0, 1.0)
    } else {
        0.0
    };
    div()
        .w_full()
        .h(px(height_px))
        .rounded_full()
        .overflow_hidden()
        .bg(rgb(colors.bg_window))
        .border_1()
        .border_color(rgb(colors.border_subtle))
        .child(
            div()
                .h_full()
                .w(relative(clamped_ratio))
                .rounded_full()
                .bg(rgb(fill_color)),
        )
        .into_any_element()
}

/// Renders a titled metric section card with a consistent surface border and padding.
fn metric_card(title: impl Into<SharedString>, colors: ThemeColors) -> gpui::Div {
    div()
        .rounded_lg()
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(rgb(colors.border_subtle))
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(colors.text_muted))
                .child(title.into()),
        )
}

/// Renders the CPU card showing global CPU utilization and per-core horizontal load bars.
fn render_cpu_card(snapshot: &SystemMetricsSnapshot, colors: ThemeColors) -> AnyElement {
    let global = snapshot.cpu.global_percent;
    let global_color = load_level_color(classify_load_level(global), colors);

    let mut card = metric_card(
        format!("CPU ({} cores)", snapshot.cpu.per_core_percent.len()),
        colors,
    )
    .child(
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text_primary))
                            .child("Total"),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(global_color))
                            .child(format!("{global:5.1}%")),
                    ),
            )
            .child(render_gauge_bar(
                global,
                MONITOR_GAUGE_HEIGHT_PX,
                global_color,
                colors,
            )),
    );

    if !snapshot.cpu.per_core_percent.is_empty() {
        let use_two_cols = snapshot.cpu.per_core_percent.len() > TWO_COLUMN_CORE_THRESHOLD;
        let render_core_row = |idx: usize, pct: f32| -> AnyElement {
            let color = load_level_color(classify_load_level(pct), colors);
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(22.0))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(format!("{idx:>2}")),
                )
                .child(div().flex_1().min_w_0().child(render_gauge_bar(
                    pct,
                    MONITOR_MINI_BAR_HEIGHT_PX,
                    color,
                    colors,
                )))
                .child(
                    div()
                        .w(px(40.0))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .child(format!("{pct:4.1}%")),
                )
                .into_any_element()
        };

        if use_two_cols {
            let mid = snapshot.cpu.per_core_percent.len().div_ceil(2);
            let mut left_col = div().flex_1().min_w_0().flex().flex_col().gap_1();
            let mut right_col = div().flex_1().min_w_0().flex().flex_col().gap_1();
            for (idx, pct) in snapshot.cpu.per_core_percent.iter().copied().enumerate() {
                if idx < mid {
                    left_col = left_col.child(render_core_row(idx, pct));
                } else {
                    right_col = right_col.child(render_core_row(idx, pct));
                }
            }
            card = card.child(
                div()
                    .flex()
                    .flex_row()
                    .gap_3()
                    .child(left_col)
                    .child(right_col),
            );
        } else {
            let mut list = div().flex().flex_col().gap_1();
            for (idx, pct) in snapshot.cpu.per_core_percent.iter().copied().enumerate() {
                list = list.child(render_core_row(idx, pct));
            }
            card = card.child(list);
        }
    }

    card.into_any_element()
}

/// Renders the Memory card with RAM and Swap utilization gauges.
fn render_memory_card(snapshot: &SystemMetricsSnapshot, colors: ThemeColors) -> AnyElement {
    let mem = &snapshot.memory;
    let ram_pct = mem.ram_percent();
    let ram_color = load_level_color(classify_load_level(ram_pct), colors);
    let swap_pct = mem.swap_percent();
    let swap_color = load_level_color(classify_load_level(swap_pct), colors);

    metric_card("MEMORY", colors)
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_xs()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text_primary))
                                .child("RAM"),
                        )
                        .child(div().text_color(rgb(colors.text_secondary)).child(format!(
                            "{} / {} ({ram_pct:.0}%)",
                            format_bytes(mem.ram_used_bytes),
                            format_bytes(mem.ram_total_bytes),
                        ))),
                )
                .child(render_gauge_bar(
                    ram_pct,
                    MONITOR_GAUGE_HEIGHT_PX,
                    ram_color,
                    colors,
                )),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_xs()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text_primary))
                                .child("SWAP"),
                        )
                        .child(div().text_color(rgb(colors.text_secondary)).child(format!(
                            "{} / {} ({swap_pct:.0}%)",
                            format_bytes(mem.swap_used_bytes),
                            format_bytes(mem.swap_total_bytes),
                        ))),
                )
                .child(render_gauge_bar(
                    swap_pct,
                    MONITOR_GAUGE_HEIGHT_PX,
                    swap_color,
                    colors,
                )),
        )
        .into_any_element()
}

/// Renders the top Memory by Process (RSS) card sorted descending by resident memory.
fn render_processes_card(snapshot: &SystemMetricsSnapshot, colors: ThemeColors) -> AnyElement {
    let total_ram = snapshot.memory.ram_total_bytes;
    let mut card = metric_card(
        format!("MEMORY BY PROCESS (of {})", format_bytes(total_ram)),
        colors,
    );

    if snapshot.top_processes.is_empty() {
        return card
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child("No process memory samples available."),
            )
            .into_any_element();
    }

    let mut rows = div().flex().flex_col().gap_1();
    for entry in snapshot.top_processes.iter().take(10) {
        let pct = usage_percent(entry.rss_bytes, total_ram);
        let scaled = (pct * PROCESS_BAR_SCALE_FACTOR).min(100.0);
        let color = load_level_color(classify_load_level(scaled), colors);
        rows = rows.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(132.0))
                        .flex_shrink_0()
                        .truncate()
                        .text_xs()
                        .text_color(rgb(colors.text_primary))
                        .child(entry.name.clone()),
                )
                .child(div().flex_1().min_w_0().child(render_gauge_bar(
                    scaled,
                    MONITOR_MINI_BAR_HEIGHT_PX,
                    color,
                    colors,
                )))
                .child(
                    div()
                        .w(px(90.0))
                        .flex_shrink_0()
                        .flex()
                        .justify_end()
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .child(format!("{} {:4.1}%", format_bytes(entry.rss_bytes), pct)),
                ),
        );
    }

    card = card.child(rows);
    card.into_any_element()
}

/// Renders the Storage card listing mounted volumes and utilization gauges.
fn render_storage_card(snapshot: &SystemMetricsSnapshot, colors: ThemeColors) -> AnyElement {
    let mut card = metric_card("STORAGE", colors);
    if snapshot.storage.is_empty() {
        return card
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child("No mounted volumes reported."),
            )
            .into_any_element();
    }

    let mut list = div().flex().flex_col().gap_2();
    for volume in snapshot.storage.iter().take(8) {
        let pct = volume.used_percent();
        let color = load_level_color(classify_load_level(pct), colors);
        list = list.child(
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .text_xs()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text_primary))
                                .child(volume.mount_point.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(rgb(colors.text_secondary))
                                .child(format!(
                                    "{} / {} ({pct:.0}%)",
                                    format_bytes(volume.used_bytes),
                                    format_bytes(volume.total_bytes),
                                )),
                        ),
                )
                .child(render_gauge_bar(
                    pct,
                    MONITOR_GAUGE_HEIGHT_PX,
                    color,
                    colors,
                )),
        );
    }

    card = card.child(list);
    card.into_any_element()
}

/// Renders the Agent Usage card (5h, 7d, pace + mood, and stale indicator when >5m old).
fn render_agent_usage_card(snapshot: &SystemMetricsSnapshot, colors: ThemeColors) -> AnyElement {
    let title = match &snapshot.agent_usage {
        UsageCacheState::Available(usage) if usage.is_stale(snapshot.collected_at_epoch_secs) => {
            let stale_mins = usage.age_secs(snapshot.collected_at_epoch_secs) / 60;
            format!("AGENT USAGE  (stale {stale_mins}m)")
        }
        _ => "AGENT USAGE".to_string(),
    };

    let card = metric_card(title, colors);
    match &snapshot.agent_usage {
        UsageCacheState::Missing => card
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child("No usage cached — needs a live Claude session"),
            )
            .into_any_element(),
        UsageCacheState::Unreadable => card
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child("Usage row unreadable — statusline format changed?"),
            )
            .into_any_element(),
        UsageCacheState::Available(usage) => {
            let five_color = load_level_color(classify_load_level(usage.five_hour_percent), colors);
            let seven_color =
                load_level_color(classify_load_level(usage.seven_day_percent), colors);
            let mood = usage.pace_mood();
            let mood_color = load_level_color(mood.load_level(), colors);
            card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.text_primary))
                                    .child("5h Window"),
                            )
                            .child(div().text_color(rgb(colors.text_secondary)).child(format!(
                                "{:.0}% · \u{21ba}{}",
                                usage.five_hour_percent, usage.five_hour_reset
                            ))),
                    )
                    .child(render_gauge_bar(
                        usage.five_hour_percent,
                        MONITOR_GAUGE_HEIGHT_PX,
                        five_color,
                        colors,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.text_primary))
                                    .child("7d Window"),
                            )
                            .child(div().text_color(rgb(colors.text_secondary)).child(format!(
                                "{:.0}% · \u{21ba}{}",
                                usage.seven_day_percent, usage.seven_day_reset
                            ))),
                    )
                    .child(render_gauge_bar(
                        usage.seven_day_percent,
                        MONITOR_GAUGE_HEIGHT_PX,
                        seven_color,
                        colors,
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_1()
                    .text_xs()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(div().text_color(rgb(colors.text_muted)).child("Pace"))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(mood_color))
                                    .child(format!("{:+}%", usage.pace_percent)),
                            ),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(mood_color))
                            .child(mood.label()),
                    ),
            )
            .into_any_element()
        }
    }
}

/// Renders the Keep Alive ("Caffeine") status card with awake timer and inline toggle action.
fn render_keep_alive_card(
    summary: &KeepAliveSummary,
    awake_secs: Option<u64>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> AnyElement {
    let awake_badge = if summary.enabled {
        let dur = format_duration_compact(awake_secs.unwrap_or(0));
        format!("\u{2615} awake {dur}")
    } else {
        "Keep Alive: Off".to_string()
    };

    metric_card("KEEP ALIVE", colors)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if summary.enabled {
                                    rgb(colors.status_running)
                                } else {
                                    rgb(colors.text_secondary)
                                })
                                .child(awake_badge),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .child(summary.headline),
                        ),
                )
                .child(
                    div()
                        .id("system-monitor-keep-alive-toggle")
                        .flex_shrink_0()
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .border_1()
                        .border_color(if summary.enabled {
                            rgb(colors.border_accent)
                        } else {
                            rgb(colors.border_subtle)
                        })
                        .bg(if summary.enabled {
                            rgb(colors.bg_surface_active)
                        } else {
                            rgb(colors.bg_window)
                        })
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.toggle_keep_alive_setting(cx);
                            }),
                        )
                        .child(if summary.enabled {
                            "Turn Off"
                        } else {
                            "Turn On"
                        }),
                ),
        )
        .into_any_element()
}

/// Renders the centered `⌘⇧M` multi-Host System Monitor modal over a click-to-dismiss backdrop scrim.
pub(crate) fn render_system_monitor_modal(
    props: SystemMonitorRenderProps<'_>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let (modal_width_px, modal_max_height_px) =
        compute_system_monitor_dimensions(props.viewport_width_px, props.viewport_height_px);
    let selected_host_id = props.state.selected_host_id().clone();
    let awake_header_text = if props.keep_alive_summary.enabled {
        format!(
            "\u{2615} awake {}",
            format_duration_compact(props.keep_alive_awake_secs.unwrap_or(0))
        )
    } else {
        "Keep Alive: Off".to_string()
    };

    let mut host_pills = div().flex().items_center().flex_wrap().gap_1p5();
    for host in props.hosts {
        let is_selected = host.id == selected_host_id;
        let dot_color = host_status_dot_color(&host.connection_status, colors);
        let host_id = host.id.clone();
        host_pills = host_pills.child(
            div()
                .id(SharedString::from(format!(
                    "system-monitor-host-pill-{}",
                    host.id
                )))
                .px_2p5()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .border_1()
                .border_color(if is_selected {
                    rgb(colors.border_accent)
                } else {
                    rgb(colors.border_subtle)
                })
                .bg(if is_selected {
                    rgb(colors.bg_surface_active)
                } else {
                    rgb(colors.bg_surface)
                })
                .when(!is_selected, |el| {
                    el.hover(|style| {
                        style
                            .bg(rgb(colors.bg_surface_hover))
                            .border_color(rgb(colors.border_accent))
                    })
                })
                .flex()
                .items_center()
                .gap_1p5()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, _window, cx| {
                        cx.stop_propagation();
                        shell.select_system_monitor_host(host_id.clone(), cx);
                    }),
                )
                .child(
                    div()
                        .size(px(MONITOR_HOST_DOT_PX))
                        .rounded_full()
                        .bg(rgb(dot_color)),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(if is_selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if is_selected {
                            rgb(colors.text_primary)
                        } else {
                            rgb(colors.text_secondary)
                        })
                        .child(host.label.clone()),
                ),
        );
    }

    let body_content: AnyElement = if let Some(snapshot) = props.state.selected_snapshot() {
        let left_column = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .child(render_cpu_card(snapshot, colors))
            .child(render_memory_card(snapshot, colors))
            .child(render_processes_card(snapshot, colors));

        let right_column = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .child(render_storage_card(snapshot, colors))
            .child(render_agent_usage_card(snapshot, colors))
            .child(render_keep_alive_card(
                props.keep_alive_summary,
                props.keep_alive_awake_secs,
                colors,
                cx,
            ));

        div()
            .flex()
            .flex_col()
            .gap_3()
            .when_some(
                props.state.selected_error().map(str::to_string),
                |el, err| {
                    el.child(
                        div()
                            .px_3()
                            .py_1p5()
                            .rounded_md()
                            .bg(rgb(colors.bg_surface))
                            .border_1()
                            .border_color(rgb(colors.status_error))
                            .text_xs()
                            .text_color(rgb(colors.status_error))
                            .child(err),
                    )
                },
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap_3()
                    .child(left_column)
                    .child(right_column),
            )
            .into_any_element()
    } else if let Some(err) = props.state.selected_error() {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .px_3()
                    .py_4()
                    .rounded_lg()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.status_error))
                    .text_xs()
                    .text_color(rgb(colors.status_error))
                    .child(format!(
                        "Unable to collect metrics for `{selected_host_id}`: {err}"
                    )),
            )
            .child(render_keep_alive_card(
                props.keep_alive_summary,
                props.keep_alive_awake_secs,
                colors,
                cx,
            ))
            .into_any_element()
    } else {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .px_3()
                    .py_6()
                    .rounded_lg()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child(format!("Collecting live metrics for `{selected_host_id}`…")),
            )
            .child(render_keep_alive_card(
                props.keep_alive_summary,
                props.keep_alive_awake_secs,
                colors,
                cx,
            ))
            .into_any_element()
    };

    let footer_status = if props.state.is_loading() {
        format!("Polling {selected_host_id}…")
    } else {
        format!("Host: {selected_host_id}")
    };

    let modal_card = div()
        .id("system-monitor-modal")
        .w(px(modal_width_px))
        .max_h(px(modal_max_height_px))
        .rounded_lg()
        .bg(rgb(colors.bg_panel))
        .border_1()
        .border_color(rgb(colors.border_accent))
        .shadow_lg()
        .overflow_hidden()
        .flex()
        .flex_col()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_shell, _, _window, cx| {
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|_shell, _, _window, cx| {
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .flex_shrink_0()
                .px_3()
                .py_2p5()
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(colors.bg_surface_active))
                                .border_1()
                                .border_color(rgb(colors.border_accent))
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .child("⌘⇧M"),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .child("System Monitor"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .id("system-monitor-header-keep-alive")
                                .px_2()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .bg(rgb(colors.bg_surface))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                .text_xs()
                                .text_color(if props.keep_alive_summary.enabled {
                                    rgb(colors.status_running)
                                } else {
                                    rgb(colors.text_muted)
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        cx.stop_propagation();
                                        shell.toggle_keep_alive_setting(cx);
                                    }),
                                )
                                .child(awake_header_text),
                        )
                        .child(
                            div()
                                .id("system-monitor-close-pill")
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .bg(rgb(colors.bg_surface))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, window, cx| {
                                        cx.stop_propagation();
                                        shell.close_system_monitor(window, cx);
                                    }),
                                )
                                .child("Esc"),
                        ),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .bg(rgb(colors.bg_window))
                .child(host_pills),
        )
        .child(
            div()
                .id("system-monitor-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_3()
                .child(body_content),
        )
        .child(
            div()
                .flex_shrink_0()
                .px_3()
                .py_1p5()
                .border_t_1()
                .border_color(rgb(colors.border_subtle))
                .bg(rgb(colors.bg_window))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child("←→ / Tab Switch Host · ⌘⇧M / Esc Close · 1s live refresh (0 Hz when closed)"),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .child(footer_status),
                ),
        );

    div()
        .id("system-monitor-backdrop")
        .occlude()
        .absolute()
        .inset_0()
        .bg(rgba(PALETTE_BACKDROP_RGBA))
        .flex()
        .justify_center()
        .items_start()
        .pt(px(MONITOR_TOP_OFFSET_PX))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.close_system_monitor(window, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.close_system_monitor(window, cx);
            }),
        )
        .child(modal_card)
}

#[cfg(test)]
mod tests {
    use code_buddy_core::{
        CpuMetrics, CpuTicksSample, HostId, MemoryMetrics, SystemMetricsSnapshot, UsageCacheState,
    };

    use super::{
        MONITOR_MAX_HEIGHT_PX, MONITOR_MAX_WIDTH_PX, SystemMonitorState,
        compute_system_monitor_dimensions,
    };

    #[test]
    fn monitor_dimensions_clamp_for_wide_and_narrow_viewports() {
        let (wide_w, wide_h) = compute_system_monitor_dimensions(1440.0, 900.0);
        assert_eq!(wide_w, MONITOR_MAX_WIDTH_PX);
        assert_eq!(wide_h, MONITOR_MAX_HEIGHT_PX);

        let (narrow_w, narrow_h) = compute_system_monitor_dimensions(360.0, 260.0);
        assert!(narrow_w <= 360.0);
        assert!(narrow_h <= 260.0);
    }

    #[test]
    fn monitor_state_tracks_host_cycling_snapshots_and_errors() {
        let hosts = vec![HostId::new("local"), HostId::new("devbox")];
        let mut state = SystemMonitorState::new(HostId::new("local"));
        assert!(state.is_loading());
        assert_eq!(state.selected_host_id(), &HostId::new("local"));

        state.apply_snapshot(SystemMetricsSnapshot {
            host_id: HostId::new("local"),
            collected_at_epoch_secs: 1000,
            cpu: CpuMetrics::default(),
            memory: MemoryMetrics::default(),
            top_processes: Vec::new(),
            storage: Vec::new(),
            agent_usage: UsageCacheState::Missing,
            raw_cpu_ticks: Some(CpuTicksSample::default()),
        });
        assert!(!state.is_loading());
        assert!(state.selected_snapshot().is_some());

        assert!(state.cycle_host(&hosts, true));
        assert_eq!(state.selected_host_id(), &HostId::new("devbox"));
        assert!(state.is_loading());

        state.apply_error(HostId::new("devbox"), "ssh timeout".into());
        assert!(!state.is_loading());
        assert_eq!(state.selected_error(), Some("ssh timeout"));

        assert!(state.cycle_host(&hosts, false));
        assert_eq!(state.selected_host_id(), &HostId::new("local"));
        assert!(state.selected_snapshot().is_some());
    }
}
