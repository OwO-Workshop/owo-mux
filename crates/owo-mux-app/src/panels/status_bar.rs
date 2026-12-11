use std::path::Path;

use gpui::{Context, FontWeight, MouseButton, div, prelude::*, px, rgb};
use owo_mux_core::{
    AuditUrgency, EcosystemStatusBadge, StatusBarSegment, StatusBarTone, StatusBarView,
    ThemeColors, parse_hex_rgb_color, summary_state_color_hex, summary_state_priority,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::simple_tooltip_builder;
use crate::theme;

/// Fixed height in logical pixels of the Row 3 quiet monospace footer (`26px`, aligned with Row 3 Col 1 command bar and Col 3 helper footer).
pub const STATUS_BAR_HEIGHT_PX: f32 = 26.0;
/// Font size in logical pixels for condensed Bottom Status Bar segment labels and values.
const STATUS_BAR_FONT_SIZE_PX: f32 = 10.5;
/// Line height in logical pixels paired with `STATUS_BAR_FONT_SIZE_PX` inside the 24 px bar.
const STATUS_BAR_LINE_HEIGHT_PX: f32 = 13.0;
/// Compact height in logical pixels of interactive status-bar controls inside the 26 px bar.
const STATUS_BAR_PILL_HEIGHT_PX: f32 = 18.0;
/// Maximum logical width in pixels for the leading active Host name inside the telemetry strip so narrow viewports never clip CPU / RAM / Disk.
const STATUS_BAR_HOST_LABEL_MAX_WIDTH_PX: f32 = 112.0;
/// Minimal clickable fallback label rendered in Row 3 Col 2 before the first system metrics snapshot arrives.
const SYSTEM_METRICS_FALLBACK_LABEL: &str = "CPU \u{2014} \u{00b7} RAM \u{2014} \u{00b7} Disk \u{2014}";
/// Default tooltip for the Row 3 Col 2 clickable system metrics control when no snapshot tooltip is available.
const SYSTEM_METRICS_FALLBACK_TOOLTIP: &str = "Click to open System Monitor (\u{2318}S)";
/// Diameter in logical pixels of the live ecosystem status dot inside the bottom status bar pill.
const ECOSYSTEM_STATUS_DOT_PX: f32 = 6.0;
/// Maximum logical width in pixels for the left-aligned `◆ <shortened-cwd> · <branch>` context strip so long paths truncate cleanly without squeezing telemetry.
const STATUS_BAR_FOLDER_LABEL_MAX_WIDTH_PX: f32 = 280.0;
/// Maximum parent-directory walk depth when resolving local `.git/HEAD` for the Row 3 Col 2 branch suffix.
const GIT_HEAD_MAX_ANCESTOR_DEPTH: usize = 8;

/// Strips ASCII control characters and surrounding whitespace from a status-bar label fragment.
fn sanitize_status_bar_fragment(raw: &str) -> String {
    raw.chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

/// Formats an active Session's working directory for Row 3 Col 2 with `~` home compression,
/// deep-path middle elision, and an optional `· <branch>` suffix (`RULE-024`).
pub(crate) fn format_status_bar_context_path(
    working_directory: Option<&str>,
    home_dir: Option<&str>,
    git_branch: Option<&str>,
    show_folder: bool,
) -> Option<String> {
    if !show_folder {
        return None;
    }
    let cleaned = sanitize_status_bar_fragment(working_directory?);
    if cleaned.is_empty() {
        return None;
    }
    let normalized = {
        let stripped = cleaned.trim_end_matches('/');
        if stripped.is_empty() { "/" } else { stripped }
    };
    let compressed = match home_dir
        .map(sanitize_status_bar_fragment)
        .map(|h| h.trim_end_matches('/').to_string())
        .filter(|h| !h.is_empty())
    {
        Some(home) if normalized == home => "~".to_string(),
        Some(home)
            if normalized.starts_with(&home)
                && normalized.as_bytes().get(home.len()) == Some(&b'/') =>
        {
            format!("~{}", &normalized[home.len()..])
        }
        _ => normalized.to_string(),
    };
    let shortened = if let Some(rest) = compressed.strip_prefix("~/") {
        let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
        if parts.len() > 3 {
            format!(
                "~/\u{2026}/{}/{}",
                parts[parts.len() - 2],
                parts[parts.len() - 1]
            )
        } else {
            compressed
        }
    } else if let Some(rest) = compressed.strip_prefix('/') {
        let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
        if parts.len() > 3 {
            format!(
                "/\u{2026}/{}/{}",
                parts[parts.len() - 2],
                parts[parts.len() - 1]
            )
        } else {
            compressed
        }
    } else {
        compressed
    };
    let branch = git_branch
        .map(sanitize_status_bar_fragment)
        .filter(|b| !b.is_empty());
    Some(match branch {
        Some(branch) => format!("{shortened} \u{00b7} {branch}"),
        None => shortened,
    })
}

/// Extracts the active branch name from `.git/HEAD` contents (`ref: refs/heads/<branch>`).
pub(crate) fn parse_git_head_branch(head_contents: &str) -> Option<String> {
    let first_line = head_contents.lines().next()?.trim();
    let raw_branch = first_line.strip_prefix("ref: refs/heads/")?;
    let branch = sanitize_status_bar_fragment(raw_branch);
    (!branch.is_empty()).then_some(branch)
}

/// Reads the checked-out local git branch for `working_directory` directly from `.git/HEAD`
/// (handling both regular repos and worktree `gitdir:` pointers without spawning subprocesses).
pub(crate) fn read_local_git_branch(working_directory: &str) -> Option<String> {
    let mut current = Path::new(working_directory);
    for _ in 0..=GIT_HEAD_MAX_ANCESTOR_DEPTH {
        let dot_git = current.join(".git");
        if dot_git.is_dir() {
            let head = std::fs::read_to_string(dot_git.join("HEAD")).ok()?;
            return parse_git_head_branch(&head);
        }
        if dot_git.is_file() {
            let pointer = std::fs::read_to_string(&dot_git).ok()?;
            let gitdir_raw = pointer
                .lines()
                .next()
                .and_then(|line| line.trim().strip_prefix("gitdir:"))
                .map(str::trim)?;
            let gitdir = {
                let candidate = Path::new(gitdir_raw);
                if candidate.is_absolute() {
                    candidate.to_path_buf()
                } else {
                    current.join(candidate)
                }
            };
            let head = std::fs::read_to_string(gitdir.join("HEAD")).ok()?;
            return parse_git_head_branch(&head);
        }
        current = current.parent()?;
    }
    None
}

/// Returns the crisp `DEBUG` status-bar indicator label only when `debug_mode` is active (zero elements when off).
pub(crate) const fn status_bar_debug_badge_label(debug_mode: bool) -> Option<&'static str> {
    if debug_mode { Some("DEBUG") } else { None }
}

/// Smoothly breathing border, surface, and label RGB colors for the Daily Audit status-bar button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AuditPillBreathingColors {
    /// Border outline breathing toward the urgency accent color.
    pub(crate) border: u32,
    /// Subtle surface tint breathing between `bg_surface` and the urgency accent color.
    pub(crate) bg: u32,
    /// Label text breathing toward the urgency accent color.
    pub(crate) text: u32,
    /// Hover border accent color.
    pub(crate) accent: u32,
}

/// Computes smoothly breathing border, surface, and label RGB colors for the Daily Audit status-bar button (`RULE-024`).
///
/// Maps `AuditUrgency::DueSoon` to `colors.context_warn` (yellow) and `AuditUrgency::Overdue` to `colors.status_error` (red).
pub(crate) fn resolve_audit_pill_breathing_colors(
    urgency: AuditUrgency,
    now_ms: u64,
    colors: ThemeColors,
) -> AuditPillBreathingColors {
    let accent = match urgency {
        AuditUrgency::DueSoon => colors.context_warn,
        AuditUrgency::Overdue => colors.status_error,
        AuditUrgency::UpToDate => colors.text_muted,
    };
    let breath = theme::smooth_breathing_intensity(now_ms, theme::CMD_B_BREATH_PERIOD_MS);
    AuditPillBreathingColors {
        border: theme::blend_rgb(colors.border_subtle, accent, 0.35 + 0.65 * breath),
        bg: theme::blend_rgb(colors.bg_surface, accent, 0.06 + 0.18 * breath),
        text: theme::blend_rgb(colors.text_secondary, accent, 0.55 + 0.45 * breath),
        accent,
    }
}

/// Ordered child slots inside the left group (`status-bar-left-group`) of `#bottom-status-bar`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatusBarLeftChild {
    /// Optional left-aligned `◆ <shortened-cwd>[ · <branch>]` context strip (`status-bar-folder-name`).
    FolderName,
    /// Optional breathing Daily Audit button (`status-bar-daily-audit-button`).
    AuditPill,
    /// Telemetry and plan-quota segments strip (`status-bar-segments`).
    Segments,
}

/// Pure layout slot assignment for `#bottom-status-bar` left group (`RULE-024`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StatusBarLayoutSlots {
    /// Ordered children of `status-bar-left-group` (`FolderName`, then optional `AuditPill`, then `Segments`).
    pub(crate) left: Vec<StatusBarLeftChild>,
}

/// Resolves the child slot layout for `#bottom-status-bar` left group (no floating center slot).
pub(crate) fn status_bar_layout_slots(view: &StatusBarView) -> StatusBarLayoutSlots {
    let mut left = Vec::with_capacity(3);
    if view.folder_name.is_some() {
        left.push(StatusBarLeftChild::FolderName);
    }
    if view.audit_pill.is_some() {
        left.push(StatusBarLeftChild::AuditPill);
    }
    left.push(StatusBarLeftChild::Segments);
    StatusBarLayoutSlots { left }
}

/// Maps a semantic `StatusBarTone` to its active `ThemeColors` 24-bit RGB hex value.
pub(crate) const fn status_bar_tone_color(tone: StatusBarTone, colors: ThemeColors) -> u32 {
    match tone {
        StatusBarTone::Green => colors.status_running,
        StatusBarTone::Yellow => colors.context_warn,
        StatusBarTone::Red => colors.status_error,
        StatusBarTone::Dim => colors.text_muted,
        StatusBarTone::Neutral => colors.text_secondary,
    }
}

/// Renders one telemetry or plan-quota segment inline (`prefix`, tone-colored `value`, and optional dim `suffix`).
fn render_status_bar_segment(segment: &StatusBarSegment, colors: ThemeColors) -> impl IntoElement {
    let value_color = status_bar_tone_color(segment.tone, colors);
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap_0p5()
        .when(!segment.prefix.is_empty(), |el| {
            el.child(
                div()
                    .text_color(rgb(colors.text_muted))
                    .child(segment.prefix.clone()),
            )
        })
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(value_color))
                .child(segment.value.clone()),
        )
        .when_some(segment.suffix.as_ref(), |el, suffix| {
            el.child(
                div()
                    .text_color(rgb(colors.text_muted))
                    .child(suffix.clone()),
            )
        })
}

/// Compact status-bar HUD pill summarizing open-world live `owod` ecosystem status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EcosystemStatusBarPill {
    /// Concise pill label (single service name when 1 service, or `"N OwO"` when multiple).
    pub(crate) label: String,
    /// Canonical hex color for the highest-priority `summary_state` across live services.
    pub(crate) dot_color_hex: &'static str,
    /// Multi-service tooltip enumerating every live component and its `summary_state`.
    pub(crate) tooltip: String,
}

/// Projects open-world [`EcosystemStatusBadge`] entries into an optional compact status-bar pill.
///
/// Returns `None` in Pillar 1 standalone mode when no live sibling services are cached.
pub(crate) fn project_ecosystem_status_bar_pill(
    badges: &[EcosystemStatusBadge],
) -> Option<EcosystemStatusBarPill> {
    if badges.is_empty() {
        return None;
    }
    let top_state = badges
        .iter()
        .map(|badge| badge.summary_state)
        .max_by_key(|state| summary_state_priority(*state))?;
    let label = if badges.len() == 1 {
        badges[0].display_label.clone()
    } else {
        format!("{} OwO", badges.len())
    };
    let tooltip = badges
        .iter()
        .map(|badge| badge.tooltip.as_str())
        .collect::<Vec<_>>()
        .join(" · ");
    Some(EcosystemStatusBarPill {
        label,
        dot_color_hex: summary_state_color_hex(top_state),
        tooltip,
    })
}

/// Renders the condensed 24 px Bottom Status Bar strictly beneath the center Terminal column.
///
/// Clicking the optional breathing Daily Audit button nudges the active agent Session to run
/// the next due audit; clicking any of the right-hand CPU / RAM / Disk stats toggles `⌘S`.
pub(crate) fn render_status_bar(
    view: &StatusBarView,
    ecosystem_badges: &[EcosystemStatusBadge],
    colors: ThemeColors,
    debug_mode: bool,
    debug_hud_open: bool,
    breathing_now_ms: u64,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let mut left_strip = div()
        .id("status-bar-segments")
        .min_w_0()
        .overflow_hidden()
        .flex()
        .flex_row()
        .items_center()
        .gap_1();

    for (idx, segment) in view.segments.iter().enumerate() {
        if idx > 0 {
            left_strip = left_strip.child(
                div()
                    .flex_shrink_0()
                    .text_color(rgb(colors.text_muted))
                    .child("\u{00b7}"),
            );
        }
        left_strip = left_strip.child(render_status_bar_segment(segment, colors));
    }

    let surface_health_pill = view
        .system_pill
        .as_ref()
        .filter(|pill| pill.metrics.is_empty() && !pill.label.is_empty());

    let surface_health = surface_health_pill.map(|pill| {
        let dot_color = status_bar_tone_color(pill.tone, colors);
        div()
            .id("status-bar-surface-health")
            .flex_shrink_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .h(px(STATUS_BAR_PILL_HEIGHT_PX))
            .px_1p5()
            .flex()
            .flex_row()
            .items_center()
            .gap_1p5()
            .tooltip(simple_tooltip_builder(pill.tooltip.clone(), colors))
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(ECOSYSTEM_STATUS_DOT_PX))
                    .h(px(ECOSYSTEM_STATUS_DOT_PX))
                    .rounded_full()
                    .bg(rgb(dot_color)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_color(rgb(colors.text_muted))
                    .child(pill.label.clone()),
            )
    });

    let system_metrics = if surface_health_pill.is_some() {
        None
    } else {
        let metrics_pill = view
            .system_pill
            .as_ref()
            .filter(|pill| !pill.metrics.is_empty());
        let tooltip = metrics_pill
            .map(|pill| pill.tooltip.clone())
            .unwrap_or_else(|| SYSTEM_METRICS_FALLBACK_TOOLTIP.to_string());
        let mut container = div()
            .id("status-bar-system-metrics")
            .flex_shrink_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .h(px(STATUS_BAR_PILL_HEIGHT_PX))
            .px_1()
            .rounded_sm()
            .cursor_pointer()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
            .tooltip(simple_tooltip_builder(tooltip, colors))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, window, cx| {
                    cx.stop_propagation();
                    shell.toggle_system_monitor(window, cx);
                }),
            );

        if let Some(pill) = metrics_pill {
            if let Some(host_label) = pill
                .host_label
                .as_deref()
                .map(str::trim)
                .filter(|label| !label.is_empty())
            {
                container = container
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(px(STATUS_BAR_HOST_LABEL_MAX_WIDTH_PX))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(rgb(colors.text_muted))
                            .child(host_label.to_string()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_color(rgb(colors.text_muted))
                            .child("\u{00b7}"),
                    );
            }
            for (idx, metric) in pill.metrics.iter().enumerate() {
                if idx > 0 {
                    container = container.child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_color(rgb(colors.text_muted))
                            .child("\u{00b7}"),
                    );
                }
                let value_color = status_bar_tone_color(metric.tone, colors);
                container = container.child(
                    div()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_0p5()
                        .when(!metric.prefix.is_empty(), |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_color(rgb(colors.text_muted))
                                    .child(metric.prefix.clone()),
                            )
                        })
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(value_color))
                                .child(metric.value.clone()),
                        ),
                );
            }
        } else {
            container = container.child(
                div()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_color(rgb(colors.text_muted))
                    .child(SYSTEM_METRICS_FALLBACK_LABEL),
            );
        }

        Some(container)
    };

    let audit_pill = view.audit_pill.as_ref().map(|pill| {
        let palette = resolve_audit_pill_breathing_colors(pill.urgency, breathing_now_ms, colors);
        let hover_bg = theme::blend_rgb(colors.bg_surface_hover, palette.accent, 0.28);
        let tooltip = pill.tooltip.clone();
        div()
            .id("status-bar-daily-audit-button")
            .flex_shrink_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .h(px(STATUS_BAR_PILL_HEIGHT_PX))
            .px_1p5()
            .rounded_sm()
            .cursor_pointer()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .border_1()
            .border_color(rgb(palette.border))
            .bg(rgb(palette.bg))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(palette.text))
            .hover(move |style| style.bg(rgb(hover_bg)).border_color(rgb(palette.accent)))
            .tooltip(simple_tooltip_builder(tooltip, colors))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, window, cx| {
                    cx.stop_propagation();
                    shell.nudge_active_session_daily_audit(window, cx);
                }),
            )
            .child(pill.label.clone())
    });

    let debug_badge = status_bar_debug_badge_label(debug_mode).map(|label| {
        let badge_label = if debug_hud_open { "DEBUG · F3" } else { label };
        div()
            .id("status-bar-debug-badge")
            .flex_shrink_0()
            .whitespace_nowrap()
            .h(px(STATUS_BAR_PILL_HEIGHT_PX))
            .px_1p5()
            .rounded_sm()
            .cursor_pointer()
            .flex()
            .flex_row()
            .items_center()
            .border_1()
            .border_color(rgb(colors.context_warn))
            .bg(if debug_hud_open {
                rgb(colors.bg_surface_active)
            } else {
                rgb(colors.bg_surface)
            })
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(colors.context_warn))
            .hover(|style| {
                style
                    .bg(rgb(colors.bg_surface_hover))
                    .border_color(rgb(colors.border_accent))
            })
            .tooltip(simple_tooltip_builder(
                if debug_hud_open {
                    "Debug Mode active · Click or press F3 to hide performance HUD"
                } else {
                    "Debug Mode active · Click or press F3 to open performance HUD"
                },
                colors,
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, _window, cx| {
                    cx.stop_propagation();
                    shell.toggle_debug_hud(cx);
                }),
            )
            .child(badge_label)
    });

    let folder_label = view.folder_name.as_ref().map(|folder| {
        div()
            .id("status-bar-folder-name")
            .min_w_0()
            .max_w(px(STATUS_BAR_FOLDER_LABEL_MAX_WIDTH_PX))
            .overflow_hidden()
            .whitespace_nowrap()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(rgb(colors.text_muted))
                    .child("\u{25c6}"),
            )
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(rgb(colors.text_secondary))
                    .child(folder.clone()),
            )
    });

    let slots = status_bar_layout_slots(view);
    let mut folder_label = folder_label;
    let mut left_strip = Some(left_strip);
    let mut audit_pill = audit_pill;
    let has_folder = view.folder_name.is_some();
    let has_segments = !view.segments.is_empty();
    let mut left_group = div()
        .id("status-bar-left-group")
        .min_w_0()
        .overflow_hidden()
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5();
    for slot in &slots.left {
        match slot {
            StatusBarLeftChild::FolderName => {
                if let Some(folder) = folder_label.take() {
                    left_group = left_group.child(folder);
                }
            }
            StatusBarLeftChild::AuditPill => {
                if let Some(pill) = audit_pill.take() {
                    left_group = left_group.child(pill);
                }
            }
            StatusBarLeftChild::Segments => {
                if has_folder && has_segments {
                    left_group = left_group.child(
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(colors.text_muted))
                            .child("\u{00b7}"),
                    );
                }
                if let Some(strip) = left_strip.take() {
                    left_group = left_group.child(strip);
                }
            }
        }
    }

    let ecosystem_pill = project_ecosystem_status_bar_pill(ecosystem_badges).map(|pill| {
        let dot_color = parse_hex_rgb_color(pill.dot_color_hex).unwrap_or(colors.text_muted);
        div()
            .id("status-bar-ecosystem-pill")
            .flex_shrink_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .h(px(STATUS_BAR_PILL_HEIGHT_PX))
            .px_1p5()
            .rounded_sm()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .border_1()
            .border_color(rgb(colors.border_subtle))
            .bg(rgb(colors.bg_surface))
            .hover(|style| {
                style
                    .bg(rgb(colors.bg_surface_hover))
                    .border_color(rgb(colors.border_accent))
            })
            .tooltip(simple_tooltip_builder(pill.tooltip, colors))
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(ECOSYSTEM_STATUS_DOT_PX))
                    .h(px(ECOSYSTEM_STATUS_DOT_PX))
                    .rounded_full()
                    .bg(rgb(dot_color)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(colors.text_secondary))
                    .child(pill.label),
            )
    });

    let right_group = div()
        .id("status-bar-right-group")
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5()
        .when_some(ecosystem_pill, |el, pill| el.child(pill))
        .when_some(debug_badge, |el, badge| el.child(badge))
        .when_some(surface_health, |el, health| el.child(health))
        .when_some(system_metrics, |el, metrics| el.child(metrics));

    div()
        .id("bottom-status-bar")
        .flex_shrink_0()
        .w_full()
        .h(px(STATUS_BAR_HEIGHT_PX))
        .px_0()
        .text_size(px(STATUS_BAR_FONT_SIZE_PX))
        .line_height(px(STATUS_BAR_LINE_HEIGHT_PX))
        .text_color(rgb(colors.text_muted))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_2()
        .child(left_group)
        .child(right_group)
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{
        AuditUrgency, CpuMetrics, HostId, MemoryMetrics, SessionTelemetry, StatusBarAuditPill,
        StatusBarInput, StatusBarSegmentKind, StatusBarSettings, StatusBarTone, StatusBarView,
        StorageVolume, SystemMetricsSnapshot, ThemeColors, ThemePreset, UsageCacheState,
        project_status_bar,
    };

    use super::{
        STATUS_BAR_HEIGHT_PX, SYSTEM_METRICS_FALLBACK_LABEL, SYSTEM_METRICS_FALLBACK_TOOLTIP,
        StatusBarLeftChild, format_status_bar_context_path, parse_git_head_branch,
        read_local_git_branch, resolve_audit_pill_breathing_colors, status_bar_debug_badge_label,
        status_bar_layout_slots, status_bar_tone_color,
    };

    #[test]
    fn status_bar_layout_left_aligns_folder_context_before_audit_and_segments() {
        let sample_audit_pill = StatusBarAuditPill {
            urgency: AuditUrgency::DueSoon,
            days_overdue: Some(1),
            recommended_audit: "clean-slate-audit".into(),
            repo_label: "OwO-Workshop/owo-mux".into(),
            last_audit_date: Some("2026-12-07".into()),
            label: "Audit".into(),
            tooltip: "Audit due".into(),
        };

        let with_audit_and_folder = StatusBarView {
            segments: Vec::new(),
            folder_name: Some("~/owo-mux · main".into()),
            audit_pill: Some(sample_audit_pill.clone()),
            system_pill: None,
        };
        let slots = status_bar_layout_slots(&with_audit_and_folder);
        assert_eq!(
            slots.left,
            vec![
                StatusBarLeftChild::FolderName,
                StatusBarLeftChild::AuditPill,
                StatusBarLeftChild::Segments,
            ]
        );

        let with_audit_only = StatusBarView {
            segments: Vec::new(),
            folder_name: None,
            audit_pill: Some(sample_audit_pill),
            system_pill: None,
        };
        let slots = status_bar_layout_slots(&with_audit_only);
        assert_eq!(
            slots.left,
            vec![StatusBarLeftChild::AuditPill, StatusBarLeftChild::Segments]
        );

        let with_folder_only = StatusBarView {
            segments: Vec::new(),
            folder_name: Some("~/owo-mux".into()),
            audit_pill: None,
            system_pill: None,
        };
        let slots = status_bar_layout_slots(&with_folder_only);
        assert_eq!(
            slots.left,
            vec![StatusBarLeftChild::FolderName, StatusBarLeftChild::Segments]
        );

        let neither = StatusBarView {
            segments: Vec::new(),
            folder_name: None,
            audit_pill: None,
            system_pill: None,
        };
        let slots = status_bar_layout_slots(&neither);
        assert_eq!(slots.left, vec![StatusBarLeftChild::Segments]);
    }

    #[test]
    fn format_status_bar_context_path_compresses_home_elides_deep_paths_and_appends_branch() {
        assert_eq!(
            format_status_bar_context_path(
                Some("/Users/example"),
                Some("/Users/example"),
                None,
                true,
            )
            .as_deref(),
            Some("~")
        );
        assert_eq!(
            format_status_bar_context_path(
                Some("/Users/example/dev/owo-mux/"),
                Some("/Users/example"),
                Some("main"),
                true,
            )
            .as_deref(),
            Some("~/dev/owo-mux · main")
        );
        assert_eq!(
            format_status_bar_context_path(
                Some("/Users/example/Documents/Data/Office/OwO/owo-mux"),
                Some("/Users/example"),
                Some("cde/706-row3"),
                true,
            )
            .as_deref(),
            Some("~/…/OwO/owo-mux · cde/706-row3")
        );
        assert_eq!(
            format_status_bar_context_path(
                Some("/Volumes/Data/.tmp/h"),
                Some("/Users/example"),
                None,
                true,
            )
            .as_deref(),
            Some("/…/.tmp/h")
        );
        assert_eq!(
            format_status_bar_context_path(Some("/tmp/h"), Some("/Users/example"), None, true)
                .as_deref(),
            Some("/tmp/h")
        );
        assert_eq!(
            format_status_bar_context_path(Some("/"), Some("/Users/example"), None, true).as_deref(),
            Some("/")
        );
        assert_eq!(
            format_status_bar_context_path(
                Some("/Users/example/dev/owo-mux"),
                Some("/Users/example"),
                Some("main"),
                false,
            ),
            None
        );
        assert_eq!(
            format_status_bar_context_path(None, Some("/Users/example"), Some("main"), true),
            None
        );
    }

    #[test]
    fn git_head_parser_and_local_branch_reader_extract_checked_out_branch()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            parse_git_head_branch("ref: refs/heads/main\n").as_deref(),
            Some("main")
        );
        assert_eq!(
            parse_git_head_branch("ref: refs/heads/cde/706-row3-footers-toast-offset\n").as_deref(),
            Some("cde/706-row3-footers-toast-offset")
        );
        assert_eq!(
            parse_git_head_branch("11fe005abcdef0123456789abcdef01234567890\n"),
            None
        );

        let root = std::env::temp_dir().join(format!(
            "owo-mux-status-bar-git-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        let repo_dir = root.join("repo");
        let nested_dir = repo_dir.join("crates/owo-mux-app");
        let worktree_gitdir = root.join("worktree-meta");
        let worktree_dir = root.join("worktree");
        std::fs::create_dir_all(repo_dir.join(".git"))?;
        std::fs::create_dir_all(&nested_dir)?;
        std::fs::create_dir_all(&worktree_gitdir)?;
        std::fs::create_dir_all(&worktree_dir)?;

        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            std::fs::write(repo_dir.join(".git/HEAD"), "ref: refs/heads/feature/demo\n")?;
            assert_eq!(
                read_local_git_branch(nested_dir.to_string_lossy().as_ref()).as_deref(),
                Some("feature/demo")
            );

            std::fs::write(
                repo_dir.join(".git/HEAD"),
                "11fe005abcdef0123456789abcdef01234567890\n",
            )?;
            assert_eq!(
                read_local_git_branch(nested_dir.to_string_lossy().as_ref()),
                None
            );

            std::fs::write(
                worktree_gitdir.join("HEAD"),
                "ref: refs/heads/cde/743-status-bar-plain-metrics\n",
            )?;
            std::fs::write(
                worktree_dir.join(".git"),
                format!("gitdir: {}\n", worktree_gitdir.display()),
            )?;
            assert_eq!(
                read_local_git_branch(worktree_dir.to_string_lossy().as_ref()).as_deref(),
                Some("cde/743-status-bar-plain-metrics")
            );
            Ok(())
        })();

        let _ = std::fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn status_bar_system_metrics_is_plain_clickable_without_pill_chrome_or_monitor_label()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(SYSTEM_METRICS_FALLBACK_LABEL, "CPU — · RAM — · Disk —");
        assert_eq!(
            SYSTEM_METRICS_FALLBACK_TOOLTIP,
            "Click to open System Monitor (⌘S)"
        );

        let source = include_str!("status_bar.rs");
        let prod = source
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .unwrap_or(source);
        assert!(
            !prod.contains("status-bar-center-group"),
            "Row 3 Col 2 must not render a floating center folder slot"
        );
        assert!(
            !prod.contains("OwO Monitor"),
            "Row 3 Col 2 must not render an OwO Monitor label"
        );
        assert!(
            !prod.contains("status-bar-owo-monitor-trigger"),
            "Row 3 Col 2 must not render the legacy OwO Monitor capsule trigger"
        );
        assert!(
            !prod.contains("open_or_focus_owo_monitor_pty_session"),
            "Row 3 Col 2 system metrics must toggle built-in System Monitor directly"
        );

        let metrics_start = prod
            .find("\"status-bar-system-metrics\"")
            .ok_or("status-bar-system-metrics should exist")?;
        let metrics_end = prod[metrics_start..]
            .find("if let Some(pill) = metrics_pill")
            .map(|offset| metrics_start + offset)
            .ok_or("metrics container setup should precede metrics branch")?;
        let metrics_header = &prod[metrics_start..metrics_end];
        assert!(
            !metrics_header.contains(".border_1()"),
            "Row 3 Col 2 system metrics must not render a pill border"
        );
        assert!(
            !metrics_header.contains(".bg(rgb(colors.bg_surface))"),
            "Row 3 Col 2 system metrics must not render a pill surface background"
        );
        assert!(
            !metrics_header.contains("rounded_full()"),
            "Row 3 Col 2 system metrics must not render a capsule radius or leading status dot"
        );
        assert!(
            metrics_header.contains(".cursor_pointer()"),
            "Row 3 Col 2 system metrics must keep pointer cursor affordance"
        );
        assert!(
            metrics_header.contains("colors.bg_surface_hover"),
            "Row 3 Col 2 system metrics must keep subtle hover affordance"
        );
        assert!(
            metrics_header.contains("shell.toggle_system_monitor(window, cx)"),
            "Row 3 Col 2 system metrics click must call toggle_system_monitor"
        );
        assert!(
            prod.contains("SYSTEM_METRICS_FALLBACK_LABEL"),
            "Row 3 Col 2 must render a clickable fallback before metrics arrive"
        );
        assert!(
            prod.contains("\"status-bar-surface-health\""),
            "Row 3 Col 2 must render a dedicated surface health strip for non-terminal surfaces"
        );
        assert!(
            prod.contains("\\u{25c6}"),
            "Row 3 Col 2 left context strip must render the ◆ diamond prefix"
        );
        Ok(())
    }

    #[test]
    fn audit_pill_breathing_colors_use_warn_yellow_and_error_red_and_pulse_smoothly() {
        let colors = ThemeColors::from_preset(ThemePreset::Midnight);
        let peak_ms = crate::theme::CMD_B_BREATH_PERIOD_MS / 2;

        let due_trough = resolve_audit_pill_breathing_colors(AuditUrgency::DueSoon, 0, colors);
        let due_peak = resolve_audit_pill_breathing_colors(AuditUrgency::DueSoon, peak_ms, colors);
        assert_eq!(due_trough.accent, colors.context_warn);
        assert_eq!(due_peak.border, colors.context_warn);
        assert_eq!(due_peak.text, colors.context_warn);
        assert_ne!(due_trough.border, due_peak.border);
        assert_ne!(due_trough.bg, due_peak.bg);

        let overdue_trough = resolve_audit_pill_breathing_colors(AuditUrgency::Overdue, 0, colors);
        let overdue_peak =
            resolve_audit_pill_breathing_colors(AuditUrgency::Overdue, peak_ms, colors);
        assert_eq!(overdue_trough.accent, colors.status_error);
        assert_eq!(overdue_peak.border, colors.status_error);
        assert_eq!(overdue_peak.text, colors.status_error);
        assert_ne!(overdue_trough.border, overdue_peak.border);
        assert_ne!(overdue_peak.border, due_peak.border);
    }

    #[test]
    fn status_bar_height_and_tone_colors_match_contract() {
        assert_eq!(STATUS_BAR_HEIGHT_PX, 26.0);
        assert_eq!(status_bar_debug_badge_label(false), None);
        assert_eq!(status_bar_debug_badge_label(true), Some("DEBUG"));
        let colors = ThemeColors::from_preset(ThemePreset::Midnight);
        assert_eq!(
            status_bar_tone_color(StatusBarTone::Green, colors),
            colors.status_running
        );
        assert_eq!(
            status_bar_tone_color(StatusBarTone::Yellow, colors),
            colors.context_warn
        );
        assert_eq!(
            status_bar_tone_color(StatusBarTone::Red, colors),
            colors.status_error
        );
        assert_eq!(
            status_bar_tone_color(StatusBarTone::Dim, colors),
            colors.text_muted
        );
        assert_eq!(
            status_bar_tone_color(StatusBarTone::Neutral, colors),
            colors.text_secondary
        );
    }

    #[test]
    fn status_bar_system_stats_map_individual_metric_tones_without_coffee_emoji()
    -> Result<(), Box<dyn std::error::Error>> {
        let colors = ThemeColors::from_preset(ThemePreset::Midnight);
        let snapshot = SystemMetricsSnapshot {
            host_id: HostId::new("local"),
            collected_at_epoch_secs: 1_000,
            cpu: CpuMetrics {
                global_percent: 34.2,
                per_core_percent: vec![34.2],
            },
            memory: MemoryMetrics {
                ram_used_bytes: 70,
                ram_total_bytes: 100,
                swap_used_bytes: 0,
                swap_total_bytes: 0,
            },
            top_processes: Vec::new(),
            storage: vec![StorageVolume {
                mount_point: "/".into(),
                used_bytes: 90,
                total_bytes: 100,
            }],
            agent_usage: UsageCacheState::Missing,
            raw_cpu_ticks: None,
        };
        let view = project_status_bar(&StatusBarInput {
            settings: StatusBarSettings::default(),
            telemetry: SessionTelemetry::default(),
            usage: &UsageCacheState::Missing,
            now_epoch_secs: 1_000,
            keep_alive_enabled: true,
            active_host_label: Some("Local"),
            system_metrics: Some(&snapshot),
        })
        .ok_or("expected visible status bar view")?;

        let pill = view
            .system_pill
            .as_ref()
            .ok_or("expected clickable system stats")?;
        assert!(!view.plain_text().contains('\u{2615}'));
        assert!(!pill.label.contains('\u{2615}'));
        assert!(!pill.tooltip.contains('\u{2615}'));
        assert_eq!(pill.host_label.as_deref(), Some("Local"));
        assert_eq!(pill.label, "Local · CPU 34% · RAM 70% · Disk 90%");
        assert_eq!(pill.metrics.len(), 3);
        assert_eq!(pill.metrics[0].kind, StatusBarSegmentKind::SystemCpu);
        assert_eq!(
            status_bar_tone_color(pill.metrics[0].tone, colors),
            colors.status_running
        );
        assert_eq!(pill.metrics[1].kind, StatusBarSegmentKind::SystemRam);
        assert_eq!(
            status_bar_tone_color(pill.metrics[1].tone, colors),
            colors.context_warn
        );
        assert_eq!(pill.metrics[2].kind, StatusBarSegmentKind::SystemDisk);
        assert_eq!(
            status_bar_tone_color(pill.metrics[2].tone, colors),
            colors.status_error
        );
        assert_eq!(
            pill.tooltip,
            "Local · Click to open System Monitor (⌘S) · Keep Alive On"
        );

        let missing = project_status_bar(&StatusBarInput {
            settings: StatusBarSettings::default(),
            telemetry: SessionTelemetry::default(),
            usage: &UsageCacheState::Missing,
            now_epoch_secs: 1_000,
            keep_alive_enabled: false,
            active_host_label: None,
            system_metrics: None,
        })
        .ok_or("expected visible status bar view without metrics")?;
        let missing_pill = missing
            .system_pill
            .as_ref()
            .ok_or("expected fallback system stats")?;
        assert_eq!(missing_pill.host_label, None);
        assert_eq!(missing_pill.label, "CPU -- · RAM -- · Disk --");
        for metric in &missing_pill.metrics {
            assert_eq!(
                status_bar_tone_color(metric.tone, colors),
                colors.text_muted
            );
        }
        assert_eq!(
            missing_pill.tooltip,
            "Click to open System Monitor (⌘S) · Keep Alive Off"
        );
        Ok(())
    }

    #[test]
    fn status_bar_per_agent_layouts_map_shell_open_cli_and_agy_tones()
    -> Result<(), Box<dyn std::error::Error>> {
        use owo_mux_core::{AgentUsageMetrics, DetectedAgentKind, project_status_bar_for_agent};

        let colors = ThemeColors::from_preset(ThemePreset::Midnight);
        let usage = UsageCacheState::Available(AgentUsageMetrics {
            epoch_secs: 1_000,
            five_hour_percent: 0.0,
            five_hour_reset: String::new(),
            seven_day_percent: 65.0,
            seven_day_reset: "4d".into(),
            pace_percent: -10,
            five_hour_disabled: true,
            five_hour_unavailable: false,
        });

        let shell_view = project_status_bar_for_agent(
            &StatusBarInput {
                settings: StatusBarSettings::default(),
                telemetry: SessionTelemetry::default(),
                usage: &usage,
                now_epoch_secs: 1_010,
                keep_alive_enabled: false,
                active_host_label: Some("Local"),
                system_metrics: None,
            },
            DetectedAgentKind::Shell,
            None,
            Some("Gem"),
        )
        .ok_or("expected quiet shell view")?;
        assert!(shell_view.segments.is_empty());
        assert_eq!(shell_view.plain_text(), "Local · CPU -- · RAM -- · Disk --");

        let open_cli_view = project_status_bar_for_agent(
            &StatusBarInput {
                settings: StatusBarSettings::default(),
                telemetry: SessionTelemetry {
                    model_label: Some("Opus 4.6".into()),
                    context_used_percent: Some(32),
                    context_tokens: Some(64_000),
                    session_cost_microdollars: Some(1_250_000),
                    ..SessionTelemetry::default()
                },
                usage: &usage,
                now_epoch_secs: 1_010,
                keep_alive_enabled: false,
                active_host_label: None,
                system_metrics: None,
            },
            DetectedAgentKind::OpenCli,
            None,
            None,
        )
        .ok_or("expected open cli view")?;
        assert_eq!(
            open_cli_view.plain_text(),
            "Opus 4.6 · ctx 32% 64k · $1.25 · CPU -- · RAM -- · Disk --"
        );
        let cost = open_cli_view
            .segments
            .iter()
            .find(|seg| seg.kind == StatusBarSegmentKind::SessionCost)
            .ok_or("expected cost segment")?;
        assert_eq!(
            status_bar_tone_color(cost.tone, colors),
            colors.text_secondary
        );

        let agy_view = project_status_bar_for_agent(
            &StatusBarInput {
                settings: StatusBarSettings::default(),
                telemetry: SessionTelemetry {
                    model_label: Some("Gemini 4 Neon·high".into()),
                    context_used_percent: Some(15),
                    context_tokens: Some(150_000),
                    ..SessionTelemetry::default()
                },
                usage: &usage,
                now_epoch_secs: 1_010,
                keep_alive_enabled: false,
                active_host_label: None,
                system_metrics: None,
            },
            DetectedAgentKind::GeminiAntigravity,
            None,
            Some("Gem"),
        )
        .ok_or("expected agy view")?;
        assert_eq!(
            agy_view.plain_text(),
            "Gemini 4 Neon·high · ctx 15% 150k · Gem · 5h off · 7d 65% (4d) · pace -10% · CPU -- · RAM -- · Disk --"
        );
        let pool_seg = agy_view
            .segments
            .iter()
            .find(|seg| seg.kind == StatusBarSegmentKind::QuotaPool)
            .ok_or("expected pool segment")?;
        assert_eq!(
            status_bar_tone_color(pool_seg.tone, colors),
            colors.text_muted
        );
        Ok(())
    }

    #[test]
    fn status_bar_system_pill_displays_local_and_remote_host_names_and_falls_back_cleanly()
    -> Result<(), Box<dyn std::error::Error>> {
        let local_snapshot = SystemMetricsSnapshot {
            host_id: HostId::new("local"),
            collected_at_epoch_secs: 1_000,
            cpu: CpuMetrics {
                global_percent: 11.0,
                per_core_percent: vec![11.0],
            },
            memory: MemoryMetrics {
                ram_used_bytes: 81,
                ram_total_bytes: 100,
                swap_used_bytes: 0,
                swap_total_bytes: 0,
            },
            top_processes: Vec::new(),
            storage: vec![StorageVolume {
                mount_point: "/".into(),
                used_bytes: 89,
                total_bytes: 100,
            }],
            agent_usage: UsageCacheState::Missing,
            raw_cpu_ticks: None,
        };
        let local_view = project_status_bar(&StatusBarInput {
            settings: StatusBarSettings::default(),
            telemetry: SessionTelemetry::default(),
            usage: &UsageCacheState::Missing,
            now_epoch_secs: 1_000,
            keep_alive_enabled: true,
            active_host_label: Some("Local"),
            system_metrics: Some(&local_snapshot),
        })
        .ok_or("expected local status bar view")?;
        let local_pill = local_view
            .system_pill
            .as_ref()
            .ok_or("expected local system pill")?;
        assert_eq!(local_pill.host_label.as_deref(), Some("Local"));
        assert_eq!(local_pill.label, "Local · CPU 11% · RAM 81% · Disk 89%");
        assert_eq!(
            local_pill.tooltip,
            "Local · Click to open System Monitor (⌘S) · Keep Alive On"
        );
        assert!(
            local_view
                .plain_text()
                .ends_with("Local · CPU 11% · RAM 81% · Disk 89%")
        );

        let remote_snapshot = SystemMetricsSnapshot {
            host_id: HostId::new("devbox"),
            collected_at_epoch_secs: 1_000,
            cpu: CpuMetrics {
                global_percent: 34.0,
                per_core_percent: vec![34.0],
            },
            memory: MemoryMetrics {
                ram_used_bytes: 44,
                ram_total_bytes: 100,
                swap_used_bytes: 0,
                swap_total_bytes: 0,
            },
            top_processes: Vec::new(),
            storage: vec![StorageVolume {
                mount_point: "/".into(),
                used_bytes: 50,
                total_bytes: 100,
            }],
            agent_usage: UsageCacheState::Missing,
            raw_cpu_ticks: None,
        };
        let remote_view = project_status_bar(&StatusBarInput {
            settings: StatusBarSettings::default(),
            telemetry: SessionTelemetry::default(),
            usage: &UsageCacheState::Missing,
            now_epoch_secs: 1_000,
            keep_alive_enabled: false,
            active_host_label: Some("  devbox  "),
            system_metrics: Some(&remote_snapshot),
        })
        .ok_or("expected remote status bar view")?;
        let remote_pill = remote_view
            .system_pill
            .as_ref()
            .ok_or("expected remote system pill")?;
        assert_eq!(remote_pill.host_label.as_deref(), Some("devbox"));
        assert_eq!(remote_pill.label, "devbox · CPU 34% · RAM 44% · Disk 50%");
        assert_eq!(
            remote_pill.tooltip,
            "devbox · Click to open System Monitor (⌘S) · Keep Alive Off"
        );
        assert!(
            remote_view
                .plain_text()
                .ends_with("devbox · CPU 34% · RAM 44% · Disk 50%")
        );

        for empty_host in [None, Some(""), Some("   ")] {
            let view = project_status_bar(&StatusBarInput {
                settings: StatusBarSettings::default(),
                telemetry: SessionTelemetry::default(),
                usage: &UsageCacheState::Missing,
                now_epoch_secs: 1_000,
                keep_alive_enabled: false,
                active_host_label: empty_host,
                system_metrics: Some(&remote_snapshot),
            })
            .ok_or("expected fallback status bar view")?;
            let pill = view
                .system_pill
                .as_ref()
                .ok_or("expected fallback system pill")?;
            assert_eq!(pill.host_label, None);
            assert_eq!(pill.label, "CPU 34% · RAM 44% · Disk 50%");
            assert!(!pill.label.starts_with('\u{00b7}'));
            assert_eq!(
                pill.tooltip,
                "Click to open System Monitor (⌘S) · Keep Alive Off"
            );
        }
        Ok(())
    }

    #[test]
    fn ecosystem_status_bar_pill_projects_arbitrary_unknown_services_and_omits_when_empty()
    -> Result<(), Box<dyn std::error::Error>> {
        use owo_mux_core::{
            EcosystemStateCache, EcosystemStateEntry, MUX_STATE_TABLE_KEY, OWO_TOKEN_ALERT_HEX,
            OWO_TOKEN_WORKING_HEX, OwOAvatarState,
        };

        assert_eq!(super::project_ecosystem_status_bar_pill(&[]), None);

        let mut cache = EcosystemStateCache::new();
        cache.apply_snapshot(vec![EcosystemStateEntry {
            service_id: "print".into(),
            key: MUX_STATE_TABLE_KEY.into(),
            summary_state: Some(OwOAvatarState::Working),
            display_label: Some("OwO Print".into()),
            updated_at_unix_ms: 1_000,
        }]);
        let single_badges = cache.project_badges(Some("mux"));
        let single_pill = super::project_ecosystem_status_bar_pill(&single_badges)
            .ok_or("expected single service pill")?;
        assert_eq!(single_pill.label, "OwO Print");
        assert_eq!(single_pill.dot_color_hex, OWO_TOKEN_WORKING_HEX);
        assert_eq!(single_pill.tooltip, "OwO Print · working");

        cache.apply_snapshot(vec![
            EcosystemStateEntry {
                service_id: "print".into(),
                key: MUX_STATE_TABLE_KEY.into(),
                summary_state: Some(OwOAvatarState::Working),
                display_label: Some("OwO Print".into()),
                updated_at_unix_ms: 1_000,
            },
            EcosystemStateEntry {
                service_id: "custom-plugin".into(),
                key: "status".into(),
                summary_state: Some(OwOAvatarState::Alert),
                display_label: None,
                updated_at_unix_ms: 2_000,
            },
        ]);
        let multi_badges = cache.project_badges(Some("mux"));
        let multi_pill = super::project_ecosystem_status_bar_pill(&multi_badges)
            .ok_or("expected multi service pill")?;
        assert_eq!(multi_pill.label, "2 OwO");
        assert_eq!(multi_pill.dot_color_hex, OWO_TOKEN_ALERT_HEX);
        assert!(multi_pill.tooltip.contains("Custom Plugin · alert"));
        assert!(multi_pill.tooltip.contains("OwO Print · working"));
        Ok(())
    }
}
