//! Pure-Rust plugin tile registry and responsive grid layout helpers for the Context Drawer (`#289`, `#291`).

use std::ops::Range;

use crate::domain::RightDrawerTab;

/// Logical drawer width threshold in pixels where a 3-slot tile grid switches from 2 columns to 3 columns.
const THREE_SLOT_THREE_COL_MIN_WIDTH_PX: f32 = 280.0;
/// Logical drawer width threshold in pixels where a 4-slot tile grid expands from a 2×2 grid to 4 columns.
const FOUR_SLOT_FOUR_COL_MIN_WIDTH_PX: f32 = 460.0;
/// Logical drawer width threshold in pixels where a 5+-slot tile grid switches from 2 columns to 3 columns.
const MANY_SLOT_THREE_COL_MIN_WIDTH_PX: f32 = 320.0;

/// Stable identifier for any built-in, sibling-app, or Rust -> WASM plugin hosted in the Context Drawer.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ContextPluginId {
    /// Built-in GitHub Tickets plugin (`⌘⇧T`).
    Tickets,
    /// Built-in session Artifacts plugin (`⌘⇧A`).
    Artifacts,
    /// Direct `OwO Speak` sibling-app Dictation tile.
    Dictation,
    /// Direct `OwO Control` sibling-app settings hub tile.
    Control,
    /// Registered custom Rust -> WASM visualization plugin keyed by its validated panel id.
    Wasm(String),
}

impl ContextPluginId {
    /// Maps a backward-compatible `RightDrawerTab` into its corresponding `ContextPluginId`.
    pub const fn from_right_drawer_tab(tab: RightDrawerTab) -> Self {
        match tab {
            RightDrawerTab::Tickets => Self::Tickets,
            RightDrawerTab::Artifact => Self::Artifacts,
            RightDrawerTab::Transcripts => Self::Dictation,
        }
    }

    /// Maps built-in and tab-backed plugins back to their backward-compatible `RightDrawerTab`.
    pub const fn as_right_drawer_tab(&self) -> Option<RightDrawerTab> {
        match self {
            Self::Tickets => Some(RightDrawerTab::Tickets),
            Self::Artifacts => Some(RightDrawerTab::Artifact),
            Self::Dictation => Some(RightDrawerTab::Transcripts),
            Self::Control | Self::Wasm(_) => None,
        }
    }

    /// Returns a stable machine-readable slug identifying this Context Drawer plugin.
    pub fn slug(&self) -> &str {
        match self {
            Self::Tickets => "tickets",
            Self::Artifacts => "artifacts",
            Self::Dictation => "dictation",
            Self::Control => "control",
            Self::Wasm(id) => id.as_str(),
        }
    }
}

/// Source classification for a Context Drawer plugin tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContextPluginKind {
    /// First-party plugin shipped inside OwO Mux (`Tickets`, `Artifacts`).
    BuiltIn,
    /// Local first-party sibling application (`OwO Speak`, `OwO Control`).
    SiblingApp,
    /// Custom Rust -> WASM visualization plugin registered at runtime.
    WasmPanel,
}

/// Compact live status indicator rendered as a tiny circular dot on a Context Drawer plugin tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContextPluginStatusDot {
    /// Plugin is connected or installed and ready.
    Active,
    /// Plugin is actively syncing, installing, or uninstalling.
    Syncing,
    /// Sibling plugin is installed and enabled but its socket is not currently listening.
    Offline,
    /// Plugin encountered an error requiring user attention.
    Error,
}

/// Rendered view-model metadata for a single tile in the flush top Context Drawer plugin grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextPluginTile {
    /// Unique identifier dispatched when the tile is clicked.
    pub id: ContextPluginId,
    /// Concise plugin name surfaced in hover tooltips and accessibility metadata.
    pub title: String,
    /// Concise secondary context label surfaced in hover tooltips and accessibility metadata.
    pub subtitle: String,
    /// Compact fallback Unicode glyph identifying the plugin in text-only contexts.
    pub glyph: &'static str,
    /// Source classification (`BuiltIn`, `SiblingApp`, or `WasmPanel`).
    pub kind: ContextPluginKind,
    /// Optional keyboard shortcut hint shown in tooltips (`⌘⇧T`, `⌘⇧A`).
    pub shortcut_hint: Option<&'static str>,
    /// Optional live count displayed beside the geometric icon inside the tile and in hover tooltips.
    pub count: Option<usize>,
    /// Optional 6 px live status dot rendered ahead of the geometric icon.
    pub status_dot: Option<ContextPluginStatusDot>,
    /// True when this tile corresponds to the currently visible Context Panel body.
    pub selected: bool,
    /// Hover tooltip copy describing the plugin name, context, count, and any keyboard shortcut.
    pub tooltip: String,
}

/// Lightweight pure-Rust summary of a registered Rust -> WASM plugin panel for Context Drawer tile projection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextDrawerWasmPluginSummary {
    /// Validated unique panel identifier.
    pub id: String,
    /// Human-readable display title shown on the plugin tile and context panel header.
    pub title: String,
    /// Current monotonic hot-reload revision counter.
    pub revision: u64,
}

/// Pure inputs required to project the ordered list of Context Drawer plugin tiles.
#[derive(Debug, Clone, Copy)]
pub struct ContextDrawerTileInputs<'a> {
    /// Currently active Context Drawer plugin.
    pub active_plugin: &'a ContextPluginId,
    /// Grouped open Tickets count for the active scope.
    pub tickets_count: usize,
    /// True while GitHub Tickets sync is currently running.
    pub tickets_syncing: bool,
    /// True when GitHub Tickets sync or config parsing reported an error.
    pub tickets_has_error: bool,
    /// Optional active repository slug or short name shown under the Tickets tile (falls back to `"Current repo"`).
    pub tickets_subtitle: Option<&'a str>,
    /// Valid discovered Artifact count for the active Session.
    pub artifacts_count: usize,
    /// True while an Artifact fetch or preview load is in flight.
    pub artifacts_loading: bool,
    /// True unless the user explicitly disabled the `Dictation` tile (`SpeakTabMode::Hidden`).
    pub dictation_visible: bool,
    /// True when `OwO Speak` is locally installed.
    pub dictation_installed: bool,
    /// Loaded `OwO Speak` transcript count.
    pub dictation_count: usize,
    /// True when `OwO Speak` is connected over its local `control.sock`.
    pub dictation_connected: bool,
    /// True while an `OwO Speak` query is currently in flight.
    pub dictation_loading: bool,
    /// True when `OwO Speak` reported a security or bridge error.
    pub dictation_has_error: bool,
    /// Optional inline busy label (`"Installing…"` / `"Uninstalling…"`) while an `OwO Speak` action is running.
    pub dictation_busy_label: Option<&'a str>,
    /// True unless the user explicitly disabled the `OwO Control` tile (`control_tile_hidden`).
    pub control_visible: bool,
    /// True when `OwO Control.app` is locally installed.
    pub control_installed: bool,
    /// Optional inline busy label (`"Installing…"` / `"Uninstalling…"`) while an `OwO Control` action is running.
    pub control_busy_label: Option<&'a str>,
    /// Registered custom Rust -> WASM plugin summaries in deterministic order.
    pub wasm_plugins: &'a [ContextDrawerWasmPluginSummary],
}

/// Resolves the effective active `ContextPluginId` from `active_tab` and an optional override (`Control` or `Wasm`),
/// falling back cleanly when a tile is hidden or a WASM plugin is no longer registered.
pub fn resolve_active_context_plugin(
    active_tab: RightDrawerTab,
    active_override: Option<&ContextPluginId>,
    dictation_visible: bool,
    control_visible: bool,
    wasm_plugins: &[ContextDrawerWasmPluginSummary],
) -> ContextPluginId {
    match active_override {
        Some(ContextPluginId::Control) if control_visible => return ContextPluginId::Control,
        Some(ContextPluginId::Wasm(id))
            if wasm_plugins.iter().any(|plugin| plugin.id == *id) =>
        {
            return ContextPluginId::Wasm(id.clone());
        }
        _ => {}
    }
    if active_tab == RightDrawerTab::Transcripts && !dictation_visible {
        return ContextPluginId::Tickets;
    }
    ContextPluginId::from_right_drawer_tab(active_tab)
}

/// Normalizes an optional repo slug or short label into a concise subtitle for the Tickets tile.
fn format_tickets_subtitle(raw: Option<&str>) -> String {
    let Some(trimmed) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return "Current repo".to_string();
    };
    trimmed
        .rsplit('/')
        .next()
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

/// Builds a concise, human-readable hover tooltip for an icon-first Context Drawer plugin tile.
fn format_plugin_tile_tooltip(
    title: &str,
    context: &str,
    count: Option<usize>,
    shortcut_hint: Option<&'static str>,
) -> String {
    let mut tooltip = format!("{title} · {context}");
    if let Some(count) = count {
        tooltip.push_str(&format!(" ({count})"));
    }
    if let Some(keys) = shortcut_hint {
        tooltip.push_str(&format!(" · {keys}"));
    }
    tooltip
}

/// Projects the deterministic ordered list of Context Drawer plugin tiles from pure drawer state.
pub fn build_context_plugin_tiles(inputs: &ContextDrawerTileInputs<'_>) -> Vec<ContextPluginTile> {
    let show_control = inputs.control_visible && inputs.control_installed;
    let mut tiles = Vec::with_capacity(
        2 + usize::from(inputs.dictation_visible)
            + usize::from(show_control)
            + inputs.wasm_plugins.len(),
    );

    let tickets_subtitle = format_tickets_subtitle(inputs.tickets_subtitle);
    let tickets_selected = *inputs.active_plugin == ContextPluginId::Tickets;
    let tickets_status_dot = if inputs.tickets_has_error {
        Some(ContextPluginStatusDot::Error)
    } else if inputs.tickets_syncing {
        Some(ContextPluginStatusDot::Syncing)
    } else {
        None
    };
    let tickets_count = Some(inputs.tickets_count);
    tiles.push(ContextPluginTile {
        id: ContextPluginId::Tickets,
        title: "Tickets".to_string(),
        tooltip: format_plugin_tile_tooltip(
            "Tickets",
            &tickets_subtitle,
            tickets_count,
            Some("⌘⇧T"),
        ),
        subtitle: tickets_subtitle,
        glyph: "☰",
        kind: ContextPluginKind::BuiltIn,
        shortcut_hint: Some("⌘⇧T"),
        count: tickets_count,
        status_dot: tickets_status_dot,
        selected: tickets_selected,
    });

    let artifacts_selected = *inputs.active_plugin == ContextPluginId::Artifacts;
    let artifacts_subtitle = "This session".to_string();
    let artifacts_count = Some(inputs.artifacts_count);
    tiles.push(ContextPluginTile {
        id: ContextPluginId::Artifacts,
        title: "Artifacts".to_string(),
        tooltip: format_plugin_tile_tooltip(
            "Artifacts",
            &artifacts_subtitle,
            artifacts_count,
            Some("⌘⇧A"),
        ),
        subtitle: artifacts_subtitle,
        glyph: "◧",
        kind: ContextPluginKind::BuiltIn,
        shortcut_hint: Some("⌘⇧A"),
        count: artifacts_count,
        status_dot: inputs
            .artifacts_loading
            .then_some(ContextPluginStatusDot::Syncing),
        selected: artifacts_selected,
    });

    if inputs.dictation_visible {
        let dictation_selected = *inputs.active_plugin == ContextPluginId::Dictation;
        let busy = inputs
            .dictation_busy_label
            .map(str::trim)
            .filter(|label| !label.is_empty());
        let (dictation_subtitle, dictation_tooltip_context, dictation_status_dot, dictation_count) =
            if let Some(busy_label) = busy {
                (
                    busy_label.to_string(),
                    busy_label,
                    Some(ContextPluginStatusDot::Syncing),
                    None,
                )
            } else if inputs.dictation_installed {
                let dot = if inputs.dictation_has_error {
                    ContextPluginStatusDot::Error
                } else if inputs.dictation_loading {
                    ContextPluginStatusDot::Syncing
                } else if inputs.dictation_connected {
                    ContextPluginStatusDot::Active
                } else {
                    ContextPluginStatusDot::Offline
                };
                let tooltip_context = if inputs.dictation_connected && !inputs.dictation_has_error {
                    "OwO Speak · Live"
                } else {
                    "OwO Speak"
                };
                (
                    "OwO Speak".to_string(),
                    tooltip_context,
                    Some(dot),
                    (inputs.dictation_count > 0).then_some(inputs.dictation_count),
                )
            } else {
                (
                    "Install OwO Speak".to_string(),
                    "Install OwO Speak",
                    None,
                    None,
                )
            };
        tiles.push(ContextPluginTile {
            id: ContextPluginId::Dictation,
            title: "Dictation".to_string(),
            tooltip: format_plugin_tile_tooltip(
                "Dictation",
                dictation_tooltip_context,
                dictation_count,
                None,
            ),
            subtitle: dictation_subtitle,
            glyph: "◎",
            kind: ContextPluginKind::SiblingApp,
            shortcut_hint: None,
            count: dictation_count,
            status_dot: dictation_status_dot,
            selected: dictation_selected,
        });
    }

    if show_control {
        let control_selected = *inputs.active_plugin == ContextPluginId::Control;
        let busy = inputs
            .control_busy_label
            .map(str::trim)
            .filter(|label| !label.is_empty());
        let (control_subtitle, control_status_dot) = if let Some(busy_label) = busy {
            (
                busy_label.to_string(),
                Some(ContextPluginStatusDot::Syncing),
            )
        } else {
            (
                "Settings Hub".to_string(),
                Some(ContextPluginStatusDot::Active),
            )
        };
        tiles.push(ContextPluginTile {
            id: ContextPluginId::Control,
            title: "OwO Control".to_string(),
            tooltip: format_plugin_tile_tooltip("OwO Control", &control_subtitle, None, None),
            subtitle: control_subtitle,
            glyph: "◈",
            kind: ContextPluginKind::SiblingApp,
            shortcut_hint: None,
            count: None,
            status_dot: control_status_dot,
            selected: control_selected,
        });
    }

    for plugin in inputs.wasm_plugins {
        let title = match plugin.title.trim() {
            "" => plugin.id.clone(),
            trimmed => trimmed.to_string(),
        };
        let subtitle = "WASM plugin".to_string();
        let selected = matches!(
            inputs.active_plugin,
            ContextPluginId::Wasm(active_id) if active_id == &plugin.id
        );
        let tooltip = format_plugin_tile_tooltip(&title, &subtitle, None, None);
        tiles.push(ContextPluginTile {
            id: ContextPluginId::Wasm(plugin.id.clone()),
            title,
            subtitle,
            glyph: "◈",
            kind: ContextPluginKind::WasmPanel,
            shortcut_hint: None,
            count: None,
            status_dot: Some(ContextPluginStatusDot::Active),
            selected,
            tooltip,
        });
    }

    tiles
}

/// Computes the balanced column count for the Context Drawer plugin tile grid given `total_tile_slots`
/// and `drawer_width_px`.
pub fn context_tile_grid_columns(total_tile_slots: usize, drawer_width_px: f32) -> usize {
    let width = if drawer_width_px.is_finite() {
        drawer_width_px
    } else {
        0.0
    };
    match total_tile_slots {
        0 | 1 => 1,
        2 => 2,
        3 => {
            if width >= THREE_SLOT_THREE_COL_MIN_WIDTH_PX {
                3
            } else {
                2
            }
        }
        4 => {
            if width >= FOUR_SLOT_FOUR_COL_MIN_WIDTH_PX {
                4
            } else {
                2
            }
        }
        _ => {
            if width >= MANY_SLOT_THREE_COL_MIN_WIDTH_PX {
                3
            } else {
                2
            }
        }
    }
}

/// Splits `0..total_tile_slots` into sequential row ranges of at most `cols` slots so GPUI can render uniform rows.
pub fn context_tile_row_ranges(total_tile_slots: usize, cols: usize) -> Vec<Range<usize>> {
    if total_tile_slots == 0 {
        return Vec::new();
    }
    let step = cols.max(1);
    let mut ranges = Vec::with_capacity(total_tile_slots.div_ceil(step));
    let mut start = 0;
    while start < total_tile_slots {
        let end = (start + step).min(total_tile_slots);
        ranges.push(start..end);
        start = end;
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::format_plugin_tile_tooltip;

    #[test]
    fn format_plugin_tile_tooltip_handles_optional_count_and_shortcut_combinations() {
        assert_eq!(
            format_plugin_tile_tooltip("Tickets", "owo-mux", Some(1), Some("⌘⇧T")),
            "Tickets · owo-mux (1) · ⌘⇧T"
        );
        assert_eq!(
            format_plugin_tile_tooltip("Tickets", "Current repo", None, Some("⌘⇧T")),
            "Tickets · Current repo · ⌘⇧T"
        );
        assert_eq!(
            format_plugin_tile_tooltip("Artifacts", "This session", Some(7), Some("⌘⇧A")),
            "Artifacts · This session (7) · ⌘⇧A"
        );
        assert_eq!(
            format_plugin_tile_tooltip("Dictation", "OwO Speak · Live", Some(19), None),
            "Dictation · OwO Speak · Live (19)"
        );
        assert_eq!(
            format_plugin_tile_tooltip("Dictation", "Install OwO Speak", None, None),
            "Dictation · Install OwO Speak"
        );
    }
}
