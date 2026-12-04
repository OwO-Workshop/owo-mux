use gpui::{
    Context, FontWeight, HighlightStyle, MouseButton, ScrollHandle, SharedString, StyledText, div,
    prelude::*, px, rgb, rgba,
};
use owo_mux_core::{
    DEFAULT_MAX_PALETTE_RESULTS, HostId, PaletteCategory, PaletteInputState, PaletteItem,
    PaletteItemKind, PalettePrefixFilter, RankedPaletteItem, ThemeColors,
    char_indices_to_byte_ranges, rank_palette_items,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::status_color;
use crate::theme;

/// Semi-transparent dark scrim behind centered search modals (`~47%` alpha black).
pub(crate) const PALETTE_BACKDROP_RGBA: u32 = 0x0000_0078;
/// Width in logical pixels of the focused text caret inside centered modal search inputs.
pub(crate) const PALETTE_CARET_WIDTH_PX: f32 = 1.5;
/// Height in logical pixels of the focused text caret inside centered modal search inputs (`text_sm`).
pub(crate) const PALETTE_CARET_HEIGHT_PX: f32 = 15.0;
/// Minimum modal card width in logical pixels on very narrow windows.
const PALETTE_MIN_WIDTH_PX: f32 = 300.0;
/// Absolute floor width in logical pixels when the window itself is narrower than `PALETTE_MIN_WIDTH_PX`.
const PALETTE_FLOOR_WIDTH_PX: f32 = 160.0;
/// Minimum modal card height in logical pixels on very short windows.
const PALETTE_MIN_HEIGHT_PX: f32 = 220.0;
/// Absolute floor height in logical pixels when the window itself is shorter than `PALETTE_MIN_HEIGHT_PX`.
const PALETTE_FLOOR_HEIGHT_PX: f32 = 140.0;
/// Reserved vertical clearance (top offset + bottom margin) when clamping modal card height.
const PALETTE_VERTICAL_CHROME_RESERVE_PX: f32 = 104.0;
/// Diameter in logical pixels of the live Session status dot rendered on Session rows inside search modals.
pub(crate) const PALETTE_STATUS_DOT_PX: f32 = 7.0;
/// Compact header badge text shown when workspace file indexing hits the 10,000-file / 1 MiB safety cap.
const PALETTE_TRUNCATED_CAP_LABEL: &str = "10k file cap";

/// Clickable prefix filter chip rendered beneath the Command Palette search input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PrefixFilterChip {
    /// Stable GPUI element identifier.
    id: &'static str,
    /// Prefix glyph inserted into the query input (`@`, `$`, `/`, `#`, `>`).
    prefix: &'static str,
    /// Compact label displayed inside the chip.
    label: &'static str,
    /// Corresponding `PalettePrefixFilter` variant highlighted when active.
    filter: PalettePrefixFilter,
}

/// Ordered prefix filter chips offered in the Command Palette header strip.
const PREFIX_FILTER_CHIPS: [PrefixFilterChip; 5] = [
    PrefixFilterChip {
        id: "palette-filter-sessions",
        prefix: "@ ",
        label: "@ Sessions",
        filter: PalettePrefixFilter::Sessions,
    },
    PrefixFilterChip {
        id: "palette-filter-terminal-text",
        prefix: "$ ",
        label: "$ Text",
        filter: PalettePrefixFilter::TerminalText,
    },
    PrefixFilterChip {
        id: "palette-filter-files",
        prefix: "/ ",
        label: "/ Files",
        filter: PalettePrefixFilter::Files,
    },
    PrefixFilterChip {
        id: "palette-filter-tickets",
        prefix: "# ",
        label: "# Tickets",
        filter: PalettePrefixFilter::Tickets,
    },
    PrefixFilterChip {
        id: "palette-filter-commands",
        prefix: "> ",
        label: "> Commands",
        filter: PalettePrefixFilter::Commands,
    },
];

/// Live UI state for the open Cmd+K fuzzy search & command palette modal.
pub(crate) struct CommandPaletteState {
    /// Pure-Rust query editor and row-selection state machine.
    pub(crate) input: PaletteInputState,
    /// GPUI scroll handle keeping the highlighted result row scrolled into view during keyboard navigation.
    pub(crate) scroll_handle: ScrollHandle,
    /// Contiguous candidate buffer holding static items in `0..static_item_count` and workspace files afterward (zero clone per keystroke).
    items: Vec<PaletteItem>,
    /// Number of leading static items (Sessions, Tickets, Artifacts, Quick Actions) preserved when replacing workspace files.
    static_item_count: usize,
    /// Cached ranked result list matching `input.query()`, updated only when query or file items change.
    ranked_results: Vec<RankedPaletteItem>,
    /// Active `(HostId, root_dir)` workspace key expected by this open palette, if any.
    file_target_key: Option<(HostId, String)>,
    /// Human-readable active workspace indicator shown in the palette footer (for example `"devbox · owo-mux"`).
    file_target_label: Option<String>,
    /// `true` while an off-thread local or remote workspace file scan is still running.
    files_loading: bool,
    /// `true` when the workspace file list hit the 10,000-file / 1 MiB safety cap.
    files_truncated: bool,
    /// Optional non-fatal error returned by local or remote file indexing.
    file_error: Option<String>,
}

impl CommandPaletteState {
    /// Creates an open Command Palette preloaded with `static_items` and any cached `initial_files`.
    pub(crate) fn new(
        mut static_items: Vec<PaletteItem>,
        initial_files: Vec<PaletteItem>,
        file_target_key: Option<(HostId, String)>,
        file_target_label: Option<String>,
        files_loading: bool,
        files_truncated: bool,
    ) -> Self {
        let static_item_count = static_items.len();
        static_items.extend(initial_files);
        let mut state = Self {
            input: PaletteInputState::new(),
            scroll_handle: ScrollHandle::new(),
            items: static_items,
            static_item_count,
            ranked_results: Vec::new(),
            file_target_key,
            file_target_label,
            files_loading,
            files_truncated,
            file_error: None,
        };
        state.refresh_ranking();
        state
    }

    /// Returns the workspace `(HostId, root_dir)` key targeted by this open palette, if any.
    pub(crate) fn file_target_key(&self) -> Option<&(HostId, String)> {
        self.file_target_key.as_ref()
    }

    /// Returns the currently ranked palette rows ready for rendering or execution.
    pub(crate) fn ranked_results(&self) -> &[RankedPaletteItem] {
        &self.ranked_results
    }

    /// Returns the currently highlighted `RankedPaletteItem`, if any.
    pub(crate) fn selected_item(&self) -> Option<&RankedPaletteItem> {
        self.ranked_results.get(self.input.selected_index())
    }

    /// Replaces indexed workspace files when background scanning finishes and re-ranks without disturbing typed query text.
    pub(crate) fn apply_file_index_result(
        &mut self,
        files: Option<(Vec<PaletteItem>, bool)>,
        error: Option<String>,
    ) {
        self.files_loading = false;
        self.file_error = error;
        if let Some((file_items, truncated)) = files {
            self.items.truncate(self.static_item_count);
            self.items.extend(file_items);
            self.files_truncated = truncated;
        }
        self.refresh_ranking();
    }

    /// Recomputes `ranked_results` from `self.items` for the active query without cloning unselected items.
    pub(crate) fn refresh_ranking(&mut self) {
        self.ranked_results =
            rank_palette_items(self.input.query(), &self.items, DEFAULT_MAX_PALETTE_RESULTS);
        self.input.clamp_selection(self.ranked_results.len());
    }

    /// Scrolls the GPUI result list so the currently selected row remains visible.
    pub(crate) fn scroll_selected_into_view(&self) {
        if !self.ranked_results.is_empty() {
            self.scroll_handle
                .scroll_to_item(self.input.selected_index());
        }
    }

    /// Toggles a leading prefix filter (`@ `, `$ `, `/ `, `# `, `> `) while preserving any already-typed terms.
    pub(crate) fn toggle_prefix_filter(&mut self, prefix: &str, filter: PalettePrefixFilter) {
        let parsed = self.input.parsed_query();
        let terms = parsed.terms.to_string();
        if parsed.filter == filter {
            self.input.set_query(&terms);
        } else if terms.is_empty() {
            self.input.set_query(prefix);
        } else {
            self.input.set_query(&format!("{prefix}{terms}"));
        }
        self.refresh_ranking();
        self.scroll_selected_into_view();
    }
}

/// Computes the clamped logical modal width and maximum height inside `(viewport_width_px, viewport_height_px)`.
pub(crate) fn compute_palette_dimensions(
    viewport_width_px: f32,
    viewport_height_px: f32,
) -> (f32, f32) {
    let available_width =
        (viewport_width_px - 2.0 * theme::COMMAND_PALETTE_EDGE_MARGIN_PX).max(0.0);
    let width = if available_width < PALETTE_MIN_WIDTH_PX {
        available_width.max(PALETTE_FLOOR_WIDTH_PX)
    } else {
        available_width.clamp(PALETTE_MIN_WIDTH_PX, theme::COMMAND_PALETTE_MAX_WIDTH_PX)
    };

    let available_height = (viewport_height_px - PALETTE_VERTICAL_CHROME_RESERVE_PX).max(0.0);
    let max_height = if available_height < PALETTE_MIN_HEIGHT_PX {
        available_height.max(PALETTE_FLOOR_HEIGHT_PX)
    } else {
        available_height.clamp(PALETTE_MIN_HEIGHT_PX, theme::COMMAND_PALETTE_MAX_HEIGHT_PX)
    };
    (width, max_height)
}

/// Builds a GPUI `StyledText` highlighting matched character indices with bold accent styling (`RULE-027`).
pub(crate) fn render_highlighted_text(
    text: &str,
    matched_indices: &[usize],
    highlight_color: u32,
) -> StyledText {
    let ranges = char_indices_to_byte_ranges(text, matched_indices);
    if ranges.is_empty() {
        return StyledText::new(text.to_string());
    }
    let style = HighlightStyle {
        color: Some(rgb(highlight_color).into()),
        font_weight: Some(FontWeight::BOLD),
        ..Default::default()
    };
    let highlights: Vec<_> = ranges.into_iter().map(|range| (range, style)).collect();
    StyledText::new(text.to_string()).with_highlights(highlights)
}

/// Returns the contextual keyboard action hint copy for the currently selected palette row.
pub(crate) fn footer_action_hint(selected: Option<&RankedPaletteItem>) -> &'static str {
    let Some(entry) = selected else {
        return "↑↓ / ^N^P Navigate   ⌘K / Esc Close";
    };
    match &entry.item.kind {
        PaletteItemKind::File {
            is_remote: false, ..
        } => "↵ Paste path   ⇧↵ Open in System   ⌘C Copy full path   Esc Close",
        PaletteItemKind::File {
            is_remote: true, ..
        } => "↵ Paste relative   ⇧↵ Paste full path   ⌘C Copy full path   Esc Close",
        PaletteItemKind::Ticket {
            linked_session_id: Some(_),
            ..
        } => "↵ Focus linked Session   ⌘C Copy   ↑↓ Navigate   Esc Close",
        PaletteItemKind::Ticket {
            linked_session_id: None,
            ..
        } => "↵ Open Dispatch   ⌘C Copy   ↑↓ Navigate   Esc Close",
        PaletteItemKind::Session { .. } => "↵ Focus Session   ↑↓ / ^N^P Navigate   Esc Close",
        PaletteItemKind::TerminalText { .. } => {
            "↵ Focus Session   ⌘C Copy line   ↑↓ / ^N^P Navigate   Esc Close"
        }
        PaletteItemKind::AttachUnattachedPane(_) => {
            "↵ Attach Live Pane   ↑↓ / ^N^P Navigate   Esc Close"
        }
        PaletteItemKind::ReopenSession(_) => "↵ Reopen Session   ↑↓ / ^N^P Navigate   Esc Close",
        PaletteItemKind::Artifact(_) => "↵ Open Artifact   ↑↓ / ^N^P Navigate   Esc Close",
        PaletteItemKind::Action(_) => "↵ Run Action   ↑↓ / ^N^P Navigate   Esc Close",
    }
}

/// Maps each `PaletteCategory` to its semantic badge foreground color in `colors`.
const fn category_badge_color(category: PaletteCategory, colors: ThemeColors) -> u32 {
    match category {
        PaletteCategory::Session => colors.status_running,
        PaletteCategory::History => colors.context_warn,
        PaletteCategory::TerminalText => colors.terminal_fg,
        PaletteCategory::File => colors.border_accent,
        PaletteCategory::Ticket => colors.status_attention,
        PaletteCategory::Artifact => colors.accent_primary,
        PaletteCategory::Action => colors.text_secondary,
    }
}

/// Renders the centered Cmd+K Command Palette modal over a click-to-dismiss backdrop scrim.
pub(crate) fn render_command_palette(
    state: &CommandPaletteState,
    viewport_width_px: f32,
    viewport_height_px: f32,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let (modal_width_px, modal_max_height_px) =
        compute_palette_dimensions(viewport_width_px, viewport_height_px);
    let query_text = state.input.query().to_string();
    let query_is_empty = query_text.is_empty();
    let selected_all = state.input.is_all_selected();
    let parsed_query = state.input.parsed_query();
    let parsed_filter = parsed_query.filter;
    let parsed_terms_empty = parsed_query.terms.is_empty();
    let selected_idx = state.input.selected_index();
    let hint_text = footer_action_hint(state.selected_item());

    let mut chip_row = div()
        .flex_shrink_0()
        .px_3()
        .py_1p5()
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .bg(rgb(colors.bg_window))
        .flex()
        .items_center()
        .justify_between()
        .gap_2();

    let mut chips = div().flex().items_center().gap_1p5();
    for chip in PREFIX_FILTER_CHIPS {
        let is_active = parsed_filter == chip.filter;
        let prefix = chip.prefix;
        let filter = chip.filter;
        chips = chips.child(
            div()
                .id(chip.id)
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .cursor_pointer()
                .border_1()
                .border_color(if is_active {
                    rgb(colors.border_accent)
                } else {
                    rgb(colors.border_subtle)
                })
                .bg(if is_active {
                    rgb(colors.bg_surface_active)
                } else {
                    rgb(colors.bg_surface)
                })
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .border_color(rgb(colors.border_accent))
                })
                .text_xs()
                .font_weight(if is_active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if is_active {
                    rgb(colors.text_primary)
                } else {
                    rgb(colors.text_secondary)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, _window, cx| {
                        cx.stop_propagation();
                        shell.toggle_command_palette_prefix(prefix, filter, cx);
                    }),
                )
                .child(chip.label),
        );
    }

    let status_pill: Option<String> = if state.files_loading {
        Some("Indexing files…".to_string())
    } else if state.files_truncated {
        Some(PALETTE_TRUNCATED_CAP_LABEL.to_string())
    } else {
        None
    };

    chip_row = chip_row.child(chips).when_some(status_pill, |el, text| {
        el.child(
            div()
                .flex_shrink_0()
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child(text),
        )
    });

    let mut results_list = div()
        .id("command-palette-results")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&state.scroll_handle)
        .p_1p5()
        .flex()
        .flex_col()
        .gap_0p5();

    if state.ranked_results.is_empty() {
        let empty_copy = if state.files_loading && parsed_filter == PalettePrefixFilter::Files {
            "Indexing workspace files…".to_string()
        } else if let Some(err) = state.file_error.as_deref()
            && parsed_filter == PalettePrefixFilter::Files
        {
            format!("File indexing unavailable: {err}")
        } else if parsed_filter == PalettePrefixFilter::TerminalText && parsed_terms_empty {
            "No captured terminal text in open Sessions.".to_string()
        } else if query_is_empty {
            "No items available.".to_string()
        } else {
            format!("No matches for \"{query_text}\"")
        };

        results_list = results_list.child(
            div()
                .px_3()
                .py_6()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child(empty_copy),
        );
    } else {
        for (idx, ranked) in state.ranked_results.iter().enumerate() {
            let is_selected = idx == selected_idx;
            let category_color = category_badge_color(ranked.item.category, colors);
            let title_styled = render_highlighted_text(
                &ranked.item.title,
                &ranked.title_matched_indices,
                colors.border_accent,
            );
            let subtitle_styled = (!ranked.item.subtitle.is_empty()).then(|| {
                render_highlighted_text(
                    &ranked.item.subtitle,
                    &ranked.subtitle_matched_indices,
                    colors.border_accent,
                )
            });

            let session_dot = match &ranked.item.kind {
                PaletteItemKind::Session { status, .. } => Some(status_color(*status, colors)),
                PaletteItemKind::AttachUnattachedPane(_) => Some(colors.status_running),
                _ => None,
            };

            let trailing_tag: Option<(&'static str, u32)> = match &ranked.item.kind {
                PaletteItemKind::Session {
                    is_active: true, ..
                } => Some(("active", colors.status_running)),
                PaletteItemKind::AttachUnattachedPane(_) => Some(("live", colors.status_running)),
                _ => ranked
                    .item
                    .shortcut
                    .map(|shortcut| (shortcut, colors.text_muted)),
            };

            let row = div()
                .id(SharedString::from(format!("palette-row-{idx}")))
                .w_full()
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .cursor_pointer()
                .border_l_2()
                .border_color(rgb(if is_selected {
                    colors.border_accent
                } else {
                    colors.bg_panel
                }))
                .bg(if is_selected {
                    rgb(colors.bg_surface_active)
                } else {
                    rgb(colors.bg_panel)
                })
                .when(!is_selected, |el| {
                    el.hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                })
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, event: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        shell.execute_command_palette_index(idx, event.modifiers.shift, window, cx);
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(colors.bg_surface))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .flex()
                                .items_center()
                                .gap_1()
                                .when_some(session_dot, |el, dot_hex| {
                                    el.child(
                                        div()
                                            .size(px(PALETTE_STATUS_DOT_PX))
                                            .rounded_full()
                                            .bg(rgb(dot_hex)),
                                    )
                                })
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(category_color))
                                        .child(ranked.item.category.label()),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_sm()
                                        .font_weight(if is_selected {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(rgb(colors.text_primary))
                                        .child(title_styled),
                                )
                                .when_some(subtitle_styled, |el, sub| {
                                    el.child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_xs()
                                            .text_color(rgb(colors.text_muted))
                                            .child(sub),
                                    )
                                }),
                        ),
                )
                .when_some(trailing_tag, |el, (tag, tag_color)| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(colors.bg_surface))
                            .border_1()
                            .border_color(rgb(colors.border_subtle))
                            .text_xs()
                            .text_color(rgb(tag_color))
                            .child(tag),
                    )
                });

            results_list = results_list.child(row);
        }
    }

    let workspace_footer_label = state.file_target_label.clone();

    let modal_card = div()
        .id("command-palette-modal")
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
                        .child(parsed_filter.badge_label().unwrap_or("⌘K")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .when(query_is_empty, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .mr_0p5()
                                    .w(px(PALETTE_CARET_WIDTH_PX))
                                    .h(px(PALETTE_CARET_HEIGHT_PX))
                                    .bg(rgb(colors.border_accent)),
                            )
                        })
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_sm()
                                .when(selected_all, |el| {
                                    el.px_0p5().rounded_sm().bg(rgb(colors.accent_primary))
                                })
                                .text_color(if query_is_empty {
                                    rgb(colors.text_muted)
                                } else {
                                    rgb(colors.text_primary)
                                })
                                .child(if query_is_empty {
                                    "Search Sessions, terminal text, files, Tickets, Artifacts, or actions…"
                                        .to_string()
                                } else {
                                    query_text
                                }),
                        )
                        .when(!query_is_empty && !selected_all, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .ml_0p5()
                                    .w(px(PALETTE_CARET_WIDTH_PX))
                                    .h(px(PALETTE_CARET_HEIGHT_PX))
                                    .bg(rgb(colors.border_accent)),
                            )
                        }),
                )
                .child(
                    div()
                        .id("command-palette-close-pill")
                        .flex_shrink_0()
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
                                shell.close_command_palette(window, cx);
                            }),
                        )
                        .child("Esc"),
                ),
        )
        .child(chip_row)
        .child(results_list)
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
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(hint_text),
                )
                .when_some(workspace_footer_label, |el, label| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(colors.text_secondary))
                            .child(label),
                    )
                }),
        );

    div()
        .id("command-palette-backdrop")
        .occlude()
        .absolute()
        .inset_0()
        .bg(rgba(PALETTE_BACKDROP_RGBA))
        .flex()
        .justify_center()
        .items_start()
        .pt(px(theme::COMMAND_PALETTE_TOP_OFFSET_PX))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.close_command_palette(window, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.close_command_palette(window, cx);
            }),
        )
        .child(modal_card)
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{
        HostId, PaletteActionKind, PaletteCategory, PaletteItem, PaletteItemKind,
        PalettePrefixFilter, TicketId,
    };

    use super::{CommandPaletteState, compute_palette_dimensions, footer_action_hint};
    use crate::theme;

    #[test]
    fn palette_dimensions_clamp_for_wide_and_narrow_viewports() {
        let (w_wide, h_wide) = compute_palette_dimensions(1360.0, 860.0);
        assert_eq!(w_wide, theme::COMMAND_PALETTE_MAX_WIDTH_PX);
        assert_eq!(h_wide, theme::COMMAND_PALETTE_MAX_HEIGHT_PX);

        let (w_narrow, h_narrow) = compute_palette_dimensions(400.0, 320.0);
        assert_eq!(
            w_narrow,
            400.0 - 2.0 * theme::COMMAND_PALETTE_EDGE_MARGIN_PX
        );
        assert!(h_narrow <= 320.0);
        assert!(h_narrow >= 140.0);
    }

    #[test]
    fn palette_state_updates_file_results_and_toggles_prefix_chips_without_losing_query() {
        let static_items = vec![PaletteItem {
            id: "action:new".into(),
            category: PaletteCategory::Action,
            title: "New Session".into(),
            subtitle: "Quick Action".into(),
            keywords: String::new(),
            shortcut: Some("⌘N"),
            default_priority: 0,
            kind: PaletteItemKind::Action(PaletteActionKind::NewSession),
        }];
        let mut state = CommandPaletteState::new(
            static_items,
            Vec::new(),
            Some((HostId::new("local"), "/repo".into())),
            Some("local · repo".into()),
            true,
            false,
        );
        assert_eq!(state.ranked_results().len(), 1);

        state.toggle_prefix_filter("/ ", PalettePrefixFilter::Files);
        assert_eq!(state.input.query(), "/ ");
        assert!(state.ranked_results().is_empty());

        let file_item = PaletteItem {
            id: "file:a".into(),
            category: PaletteCategory::File,
            title: "src/lib.rs".into(),
            subtitle: "local · repo".into(),
            keywords: String::new(),
            shortcut: None,
            default_priority: 0,
            kind: PaletteItemKind::File {
                host_id: HostId::new("local"),
                root_dir: "/repo".into(),
                relative_path: "src/lib.rs".into(),
                is_remote: false,
            },
        };
        state.apply_file_index_result(Some((vec![file_item], false)), None);
        assert_eq!(state.ranked_results().len(), 1);
        assert!(footer_action_hint(state.selected_item()).contains("⇧↵ Open in System"));

        state.toggle_prefix_filter("/ ", PalettePrefixFilter::Files);
        assert_eq!(state.input.query(), "");

        let ticket_hint = footer_action_hint(Some(&owo_mux_core::RankedPaletteItem {
            item: PaletteItem {
                id: "t".into(),
                category: PaletteCategory::Ticket,
                title: "#102".into(),
                subtitle: String::new(),
                keywords: String::new(),
                shortcut: None,
                default_priority: 0,
                kind: PaletteItemKind::Ticket {
                    ticket_id: TicketId::new("owner/repo#102"),
                    linked_session_id: None,
                },
            },
            score: 10,
            title_matched_indices: Vec::new(),
            subtitle_matched_indices: Vec::new(),
        }));
        assert!(ticket_hint.contains("Open Dispatch"));
    }

    #[test]
    fn palette_state_supports_terminal_text_filter_chip_empty_gating_and_footer_hint() {
        let static_items = vec![
            PaletteItem {
                id: "action:new".into(),
                category: PaletteCategory::Action,
                title: "New Session".into(),
                subtitle: "Quick Action".into(),
                keywords: String::new(),
                shortcut: Some("⌘N"),
                default_priority: 0,
                kind: PaletteItemKind::Action(PaletteActionKind::NewSession),
            },
            PaletteItem {
                id: "term-text:7:0".into(),
                category: PaletteCategory::TerminalText,
                title: "error[E0308]: mismatched types".into(),
                subtitle: "Build Tab · local".into(),
                keywords: "terminal text output Build Tab local".into(),
                shortcut: None,
                default_priority: 30_000,
                kind: PaletteItemKind::TerminalText {
                    session_id: owo_mux_core::SessionId::new(7),
                },
            },
        ];

        assert!(
            super::PREFIX_FILTER_CHIPS
                .iter()
                .any(|chip| chip.filter == PalettePrefixFilter::TerminalText && chip.label == "$ Text"),
            "command palette header must expose the `$ Text` filter chip"
        );

        let mut state = CommandPaletteState::new(static_items, Vec::new(), None, None, false, false);
        assert_eq!(
            state.ranked_results().len(),
            1,
            "empty All mode must keep TerminalText hidden"
        );
        assert_eq!(state.ranked_results()[0].item.category, PaletteCategory::Action);

        state.toggle_prefix_filter("$ ", PalettePrefixFilter::TerminalText);
        assert_eq!(state.input.query(), "$ ");
        assert_eq!(state.ranked_results().len(), 1);
        assert_eq!(
            state.ranked_results()[0].item.category,
            PaletteCategory::TerminalText
        );
        assert!(footer_action_hint(state.selected_item()).contains("Focus Session"));
        assert!(footer_action_hint(state.selected_item()).contains("Copy line"));

        state.toggle_prefix_filter("$ ", PalettePrefixFilter::TerminalText);
        assert_eq!(state.input.query(), "");

        state.input.set_query("E0308");
        state.refresh_ranking();
        assert_eq!(state.ranked_results().len(), 1);
        assert_eq!(
            state.ranked_results()[0].item.kind,
            PaletteItemKind::TerminalText {
                session_id: owo_mux_core::SessionId::new(7),
            }
        );
    }
}
