use std::collections::HashMap;

use gpui::{
    AnyElement, Context, FontWeight, MouseButton, ScrollHandle, SharedString, div, prelude::*, px,
    rgb, rgba,
};
use owo_mux_core::{
    HostId, PaletteInputState, RankedSessionTrackerItem, SessionHistoryEntry, SessionId,
    SessionTrackerItem, SessionTrackerSection, ThemeColors, UnattachedPaneItem,
    format_relative_closed_age, rank_session_tracker_items, tracker_item_live_session_id,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::command_palette::{
    PALETTE_BACKDROP_RGBA, PALETTE_CARET_HEIGHT_PX, PALETTE_CARET_WIDTH_PX, PALETTE_STATUS_DOT_PX,
    compute_palette_dimensions, render_highlighted_text,
};
use crate::panels::simple_tooltip_builder;
use crate::theme;

/// Returns the trailing action badge label (`"Focus"`, `"Attach"`, or `"Reopen"`) for a Session Tracker row.
pub(crate) const fn tracker_row_action_label(
    item: &SessionTrackerItem,
    is_live: bool,
) -> &'static str {
    if is_live {
        return "Focus";
    }
    match item {
        SessionTrackerItem::UnattachedPane(_) => "Attach",
        SessionTrackerItem::PreviousSession(_) => "Reopen",
    }
}

/// Live UI state for the open `Cmd+Shift+S` Session Tracker & History modal.
pub(crate) struct SessionTrackerState {
    /// Pure-Rust query editor and row-selection state machine shared with `Cmd+K` (`RULE-027`).
    pub(crate) input: PaletteInputState,
    /// GPUI scroll handle keeping the highlighted row scrolled into view during keyboard navigation.
    pub(crate) scroll_handle: ScrollHandle,
    /// Snapshot of live unattached `tmux` panes shown in the top section.
    unattached_panes: Vec<UnattachedPaneItem>,
    /// Snapshot of closed Sessions loaded from `session-history.json` shown in the second section.
    history_entries: Vec<SessionHistoryEntry>,
    /// Map of currently open live Sessions keyed by `(host_id, tmux_pane_id)` so live rows display `"Focus"`.
    live_sessions_by_pane: HashMap<(HostId, String), SessionId>,
    /// Filtered and section-ordered rows matching `input.query()`.
    ranked_items: Vec<RankedSessionTrackerItem>,
    /// Wall-clock UNIX epoch timestamp in milliseconds captured when opened or refreshed for relative ages.
    opened_at_epoch_ms: u64,
}

impl SessionTrackerState {
    /// Creates an open Session Tracker modal preloaded with pure `unattached_panes` and `history_entries` slices.
    #[cfg(test)]
    pub(crate) fn new(
        unattached_panes: &[UnattachedPaneItem],
        history_entries: &[SessionHistoryEntry],
        opened_at_epoch_ms: u64,
    ) -> Self {
        Self::new_with_live_sessions(
            unattached_panes,
            history_entries,
            HashMap::new(),
            opened_at_epoch_ms,
        )
    }

    /// Creates an open Session Tracker modal preloaded with `unattached_panes`, `history_entries`,
    /// and `live_sessions_by_pane` so rows matching an already-open live Session display `"Focus"`.
    pub(crate) fn new_with_live_sessions(
        unattached_panes: &[UnattachedPaneItem],
        history_entries: &[SessionHistoryEntry],
        live_sessions_by_pane: HashMap<(HostId, String), SessionId>,
        opened_at_epoch_ms: u64,
    ) -> Self {
        let mut state = Self {
            input: PaletteInputState::new(),
            scroll_handle: ScrollHandle::new(),
            unattached_panes: unattached_panes.to_vec(),
            history_entries: history_entries.to_vec(),
            live_sessions_by_pane,
            ranked_items: Vec::new(),
            opened_at_epoch_ms,
        };
        state.refresh_ranking();
        state
    }

    /// Returns the already-open live `SessionId` matching `item` in this tracker snapshot, if any.
    pub(crate) fn live_session_id_for_item(&self, item: &SessionTrackerItem) -> Option<SessionId> {
        tracker_item_live_session_id(item, &self.live_sessions_by_pane)
    }

    /// Returns the currently ranked rows in display order (`UnattachedLivePanes` followed by `PreviousSessions`).
    pub(crate) fn ranked_items(&self) -> &[RankedSessionTrackerItem] {
        &self.ranked_items
    }

    /// Returns the currently highlighted row, if any.
    pub(crate) fn selected_item(&self) -> Option<&RankedSessionTrackerItem> {
        self.ranked_items.get(self.input.selected_index())
    }

    /// Returns `true` when at least one closed Session is stored in history.
    pub(crate) fn has_history(&self) -> bool {
        !self.history_entries.is_empty()
    }

    /// Returns the total number of unattached live panes in this tracker snapshot.
    pub(crate) fn unattached_count(&self) -> usize {
        self.unattached_panes.len()
    }

    /// Returns the total number of previous closed Sessions in this tracker snapshot.
    pub(crate) fn history_count(&self) -> usize {
        self.history_entries.len()
    }

    /// Replaces the backing unattached-pane and history snapshots without losing the typed search query.
    #[cfg(test)]
    pub(crate) fn replace_data(
        &mut self,
        unattached_panes: &[UnattachedPaneItem],
        history_entries: &[SessionHistoryEntry],
        now_epoch_ms: u64,
    ) {
        self.replace_data_with_live_sessions(
            unattached_panes,
            history_entries,
            HashMap::new(),
            now_epoch_ms,
        );
    }

    /// Replaces the backing unattached-pane, history, and live-session snapshots without losing the search query.
    pub(crate) fn replace_data_with_live_sessions(
        &mut self,
        unattached_panes: &[UnattachedPaneItem],
        history_entries: &[SessionHistoryEntry],
        live_sessions_by_pane: HashMap<(HostId, String), SessionId>,
        now_epoch_ms: u64,
    ) {
        self.unattached_panes = unattached_panes.to_vec();
        self.history_entries = history_entries.to_vec();
        self.live_sessions_by_pane = live_sessions_by_pane;
        self.opened_at_epoch_ms = now_epoch_ms;
        self.refresh_ranking();
    }

    /// Recomputes `ranked_items` for the current query and clamps keyboard row selection.
    pub(crate) fn refresh_ranking(&mut self) {
        self.ranked_items = rank_session_tracker_items(
            self.input.query(),
            &self.unattached_panes,
            &self.history_entries,
        );
        self.input.clamp_selection(self.ranked_items.len());
    }

    /// Scrolls the GPUI result list so the currently selected row (and top section header at index `0`) stays visible.
    pub(crate) fn scroll_selected_into_view(&self) {
        if let Some(child_idx) =
            results_list_scroll_target_index(&self.ranked_items, self.input.selected_index())
        {
            self.scroll_handle.scroll_to_item(child_idx);
        }
    }
}

/// Maps a logical row `selected_index` into the direct-child scroll target inside `results_list`.
///
/// Returns `Some(0)` when selecting row `0` so wrapping back to the top keeps the leading section header visible.
pub(crate) fn results_list_scroll_target_index(
    ranked: &[RankedSessionTrackerItem],
    selected_index: usize,
) -> Option<usize> {
    if selected_index >= ranked.len() {
        return None;
    }
    if selected_index == 0 {
        return Some(0);
    }
    let mut child_idx = 0usize;
    let mut prev_section: Option<SessionTrackerSection> = None;
    for (idx, entry) in ranked.iter().enumerate() {
        let section = entry.item.section();
        if prev_section != Some(section) {
            child_idx = child_idx.saturating_add(1);
            prev_section = Some(section);
        }
        if idx == selected_index {
            return Some(child_idx);
        }
        child_idx = child_idx.saturating_add(1);
    }
    None
}

/// Returns the contextual keyboard action hint copy for the currently selected Session Tracker row.
#[cfg(test)]
pub(crate) fn footer_action_hint(selected: Option<&RankedSessionTrackerItem>) -> &'static str {
    footer_action_hint_for_live(selected, false)
}

/// Returns the contextual keyboard action hint copy accounting for whether `selected` matches an already-open live Session.
pub(crate) fn footer_action_hint_for_live(
    selected: Option<&RankedSessionTrackerItem>,
    is_live: bool,
) -> &'static str {
    let Some(entry) = selected else {
        return "↑↓ / ^N^P Navigate   ⌘⇧S / Esc Close";
    };
    if is_live {
        return "↵ Focus Live Session   ↑↓ / ^N^P Navigate   ⌘⇧S / Esc Close";
    }
    match &entry.item {
        SessionTrackerItem::UnattachedPane(_) => {
            "↵ Attach Live Pane   ↑↓ / ^N^P Navigate   ⌘⇧S / Esc Close"
        }
        SessionTrackerItem::PreviousSession(_) => {
            "↵ Reopen Session   ↑↓ / ^N^P Navigate   ⌘⇧S / Esc Close"
        }
    }
}

/// Formats the compact footer summary counts for the Session Tracker modal.
pub(crate) fn format_tracker_counts(unattached_count: usize, history_count: usize) -> String {
    match (unattached_count, history_count) {
        (0, 0) => "Empty".to_string(),
        (live, 0) => format!("{live} live"),
        (0, saved) => format!("{saved} saved"),
        (live, saved) => format!("{live} live · {saved} saved"),
    }
}

/// Resolves the compact leading badge label for a closed `SessionHistoryEntry`, preferring `buddy_icon` over legacy `buddy_species`.
pub(crate) fn history_row_badge_label(entry: &SessionHistoryEntry) -> &'static str {
    entry
        .buddy_icon
        .map(|icon| icon.label())
        .or_else(|| entry.buddy_species.map(owo_mux_core::BuddySpecies::label))
        .unwrap_or("History")
}

/// Renders a section heading divider inside the Session Tracker list (`UNATTACHED LIVE PANES (N)` / `PREVIOUS SESSIONS (N)`).
fn render_section_header(
    section: SessionTrackerSection,
    count: usize,
    is_first: bool,
    colors: ThemeColors,
) -> impl IntoElement {
    div()
        .px_2p5()
        .when(is_first, |el| el.pt_1())
        .when(!is_first, |el| el.pt_2p5())
        .pb_1()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(colors.text_muted))
                .child(format!("{} ({count})", section.heading())),
        )
}

/// Renders the green-dot `"Live"` status badge shared by live unattached panes and already-open live history matches (`RULE-027`).
fn render_live_leading_badge(colors: ThemeColors) -> AnyElement {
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
        .child(
            div()
                .size(px(PALETTE_STATUS_DOT_PX))
                .rounded_full()
                .bg(rgb(colors.status_running)),
        )
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.status_running))
                .child("Live"),
        )
        .into_any_element()
}

/// Renders one interactive Session Tracker row sharing layout, selection styling, click execution, and highlighted text (`RULE-027`).
fn render_tracker_row(
    idx: usize,
    ranked: &RankedSessionTrackerItem,
    is_selected: bool,
    is_live: bool,
    opened_at_epoch_ms: u64,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> AnyElement {
    let title_styled = render_highlighted_text(
        ranked.item.title(),
        &ranked.title_matched_indices,
        colors.border_accent,
    );
    let subtitle_styled = (!ranked.subtitle.is_empty()).then(|| {
        render_highlighted_text(
            &ranked.subtitle,
            &ranked.subtitle_matched_indices,
            colors.border_accent,
        )
    });
    let action_label = tracker_row_action_label(&ranked.item, is_live);

    let (leading_badge, trailing_controls): (AnyElement, AnyElement) = match &ranked.item {
        SessionTrackerItem::UnattachedPane(pane) => {
            let badge = render_live_leading_badge(colors);

            let trailing = div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(pane.tmux_pane_id.clone()),
                )
                .child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .text_xs()
                        .text_color(rgb(colors.status_running))
                        .child(action_label),
                )
                .into_any_element();

            (badge, trailing)
        }
        SessionTrackerItem::PreviousSession(entry) => {
            let age_label = format_relative_closed_age(entry.closed_at_ms, opened_at_epoch_ms);
            let entry_for_delete = entry.clone();

            let badge = if is_live {
                render_live_leading_badge(colors)
            } else {
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(colors.context_warn))
                    .child(history_row_badge_label(entry))
                    .into_any_element()
            };

            let trailing = div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(age_label),
                )
                .child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .text_xs()
                        .text_color(rgb(if is_live {
                            colors.status_running
                        } else {
                            colors.text_secondary
                        }))
                        .child(action_label),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("session-tracker-delete-{idx}")))
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .border_color(rgb(colors.status_error))
                                .text_color(rgb(colors.status_error))
                        })
                        .tooltip(simple_tooltip_builder("Remove from history", colors))
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.delete_session_history_entry(entry_for_delete.clone(), cx);
                            }),
                        )
                        .child("×"),
                )
                .into_any_element();

            (badge, trailing)
        }
    };

    div()
        .id(SharedString::from(format!("session-tracker-row-{idx}")))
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
            cx.listener(move |shell, _, window, cx| {
                cx.stop_propagation();
                shell.execute_session_tracker_index(idx, window, cx);
            }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .child(leading_badge)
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
        .child(trailing_controls)
        .into_any_element()
}

/// Renders the centered `Cmd+Shift+S` Session Tracker & History modal over a click-to-dismiss backdrop scrim.
pub(crate) fn render_session_tracker(
    state: &SessionTrackerState,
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
    let selected_idx = state.input.selected_index();
    let selected_item = state.selected_item();
    let selected_is_live = selected_item
        .is_some_and(|entry| state.live_session_id_for_item(&entry.item).is_some());
    let hint_text = footer_action_hint_for_live(selected_item, selected_is_live);
    let counts_text = format_tracker_counts(state.unattached_count(), state.history_count());
    let has_history = state.has_history();

    let unattached_matches = state
        .ranked_items
        .iter()
        .filter(|entry| entry.item.section() == SessionTrackerSection::UnattachedLivePanes)
        .count();
    let history_matches = state.ranked_items.len().saturating_sub(unattached_matches);

    let mut results_list = div()
        .id("session-tracker-results")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&state.scroll_handle)
        .p_1p5()
        .flex()
        .flex_col()
        .gap_0p5();

    if state.ranked_items.is_empty() {
        let empty_copy = if query_is_empty {
            "No previous Sessions or unattached panes yet. Closed Sessions appear here.".to_string()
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
        let mut rendered_section: Option<SessionTrackerSection> = None;
        for (idx, ranked) in state.ranked_items.iter().enumerate() {
            let section = ranked.item.section();
            if rendered_section != Some(section) {
                let is_first = rendered_section.is_none();
                let section_count = match section {
                    SessionTrackerSection::UnattachedLivePanes => unattached_matches,
                    SessionTrackerSection::PreviousSessions => history_matches,
                };
                results_list = results_list.child(render_section_header(
                    section,
                    section_count,
                    is_first,
                    colors,
                ));
                rendered_section = Some(section);
            }
            let row_is_live = state.live_session_id_for_item(&ranked.item).is_some();
            results_list = results_list.child(render_tracker_row(
                idx,
                ranked,
                idx == selected_idx,
                row_is_live,
                state.opened_at_epoch_ms,
                colors,
                cx,
            ));
        }
    }

    let modal_card = div()
        .id("session-tracker-modal")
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
                        .child("⌘⇧S"),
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
                                    "Search previous Sessions or live panes by title, host, or path…"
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
                .when(has_history, |el| {
                    el.child(
                        div()
                            .id("session-tracker-clear-history")
                            .flex_shrink_0()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(rgb(colors.bg_surface))
                            .border_1()
                            .border_color(rgb(colors.border_subtle))
                            .hover(|style| {
                                style
                                    .bg(rgb(colors.bg_surface_hover))
                                    .border_color(rgb(colors.status_error))
                                    .text_color(rgb(colors.status_error))
                            })
                            .tooltip(simple_tooltip_builder(
                                "Clear all previous Session history",
                                colors,
                            ))
                            .text_xs()
                            .text_color(rgb(colors.text_muted))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|shell, _, _window, cx| {
                                    cx.stop_propagation();
                                    shell.clear_session_history(cx);
                                }),
                            )
                            .child("Clear"),
                    )
                })
                .child(
                    div()
                        .id("session-tracker-close-pill")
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
                                shell.close_session_tracker(window, cx);
                            }),
                        )
                        .child("Esc"),
                ),
        )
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
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .child(counts_text),
                ),
        );

    div()
        .id("session-tracker-backdrop")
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
                shell.close_session_tracker(window, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.close_session_tracker(window, cx);
            }),
        )
        .child(modal_card)
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{
        BuddyIconId, BuddySpecies, HostId, KeyModifiers, PaletteKeyAction, SessionHistoryEntry,
        SessionTrackerAction, SessionTrackerItem, StandardBuddy, UnattachedPaneItem,
        resolve_session_tracker_action,
    };

    use super::{
        SessionTrackerState, footer_action_hint, footer_action_hint_for_live,
        format_tracker_counts, history_row_badge_label, results_list_scroll_target_index,
        tracker_row_action_label,
    };

    fn sample_pane(title: &str, pane_id: &str) -> UnattachedPaneItem {
        UnattachedPaneItem {
            host_id: HostId::new("devbox"),
            tmux_pane_id: pane_id.into(),
            tmux_window_id: "@1".into(),
            title: title.into(),
            working_directory: Some("/workspace/owo-mux".into()),
            current_command: Some("zsh".into()),
        }
    }

    fn sample_history(title: &str, host: &str, closed_at_ms: u64) -> SessionHistoryEntry {
        SessionHistoryEntry {
            title: title.into(),
            host_id: HostId::new(host),
            working_directory: Some("/home/user/project".into()),
            tmux_pane_id: None,
            buddy_species: Some(BuddySpecies::OwoBot),
            buddy_icon: None,
            linked_ticket_id: None,
            closed_at_ms,
        }
    }

    #[test]
    fn tracker_state_navigates_filters_and_computes_section_scroll_targets() {
        let panes = vec![sample_pane("live-build", "%3")];
        let history = vec![
            sample_history("API worker", "local", 2_000),
            sample_history("Docs site", "devbox", 1_000),
        ];

        let mut state = SessionTrackerState::new(&panes, &history, 10_000);
        assert_eq!(state.ranked_items().len(), 3);
        assert_eq!(
            results_list_scroll_target_index(state.ranked_items(), 0),
            Some(0)
        );
        assert_eq!(
            results_list_scroll_target_index(state.ranked_items(), 1),
            Some(3)
        );
        assert_eq!(
            results_list_scroll_target_index(state.ranked_items(), 2),
            Some(4)
        );
        assert_eq!(
            results_list_scroll_target_index(state.ranked_items(), 3),
            None
        );

        assert!(footer_action_hint(state.selected_item()).contains("Attach Live Pane"));
        assert!(footer_action_hint(state.selected_item()).contains("⌘⇧S / Esc Close"));
        assert!(footer_action_hint(None).contains("⌘⇧S / Esc Close"));

        let plain = KeyModifiers {
            control: false,
            alt: false,
            shift: false,
            platform: false,
        };
        let cmd_only = KeyModifiers {
            control: false,
            alt: false,
            shift: false,
            platform: true,
        };
        let cmd_shift = KeyModifiers {
            control: false,
            alt: false,
            shift: true,
            platform: true,
        };
        let action = state.input.handle_key_with_dismiss_chord(
            "down",
            None,
            plain,
            state.ranked_items().len(),
            "s",
            true,
        );
        assert_eq!(action, PaletteKeyAction::SelectNext);
        assert_eq!(
            state.input.handle_key_with_dismiss_chord(
                "s",
                Some("s"),
                cmd_only,
                state.ranked_items().len(),
                "s",
                true,
            ),
            PaletteKeyAction::Consumed
        );
        assert_eq!(
            state.input.handle_key_with_dismiss_chord(
                "s",
                Some("S"),
                cmd_shift,
                state.ranked_items().len(),
                "s",
                true,
            ),
            PaletteKeyAction::Dismiss
        );
        assert_eq!(state.input.selected_index(), 1);
        assert!(footer_action_hint(state.selected_item()).contains("Reopen Session"));

        state.input.set_query("docs");
        state.refresh_ranking();
        assert_eq!(state.ranked_items().len(), 1);
        assert_eq!(state.input.selected_index(), 0);
        assert!(matches!(
            &state.ranked_items()[0].item,
            SessionTrackerItem::PreviousSession(entry) if entry.title == "Docs site"
        ));

        let mut icon_entry = sample_history("Icon test", "local", 3_000);
        icon_entry.buddy_icon = Some(BuddyIconId::OwOStandard(StandardBuddy::Spark));
        assert_eq!(history_row_badge_label(&icon_entry), "Spark");
        icon_entry.buddy_icon = None;
        assert_eq!(history_row_badge_label(&icon_entry), "Owo");
        icon_entry.buddy_species = None;
        assert_eq!(history_row_badge_label(&icon_entry), "History");

        state.replace_data(&panes, &[], 12_000);
        assert!(!state.has_history());
        assert!(state.ranked_items().is_empty());
        assert_eq!(format_tracker_counts(1, 0), "1 live");
        assert_eq!(format_tracker_counts(0, 0), "Empty");
        assert_eq!(format_tracker_counts(2, 5), "2 live · 5 saved");
    }

    #[test]
    fn session_tracker_routes_live_sessions_to_focus_instead_of_reopen_or_duplicate_attach() {
        use std::collections::HashMap;
        use owo_mux_core::SessionId;

        let local_host = HostId::new("local");
        let remote_host = HostId::new("devbox");

        let already_live_unattached_pane = sample_pane("live-build", "%3");
        let genuinely_unattached_pane = sample_pane("detached-worker", "%9");

        let mut live_remote_history = sample_history("Renamed remote session", "devbox", 5_000);
        live_remote_history.tmux_pane_id = Some("%3".into());
        live_remote_history.working_directory = Some("/different/dir".into());

        let mut live_local_history = sample_history("Local tmux session", "local", 4_000);
        live_local_history.tmux_pane_id = Some("%1".into());

        let mut unattached_matching_history = sample_history("Saved worker", "devbox", 3_000);
        unattached_matching_history.tmux_pane_id = Some("%9".into());

        let closed_history = sample_history("Closed session", "local", 2_000);

        let live_sessions = HashMap::from([
            ((remote_host.clone(), "%3".to_string()), SessionId::new(42)),
            ((local_host.clone(), "%1".to_string()), SessionId::new(7)),
        ]);
        let unattached = vec![genuinely_unattached_pane.clone()];

        assert_eq!(
            resolve_session_tracker_action(
                &SessionTrackerItem::UnattachedPane(already_live_unattached_pane.clone()),
                &live_sessions,
                &unattached,
            ),
            SessionTrackerAction::FocusLiveSession(SessionId::new(42))
        );
        assert_eq!(
            resolve_session_tracker_action(
                &SessionTrackerItem::UnattachedPane(genuinely_unattached_pane.clone()),
                &live_sessions,
                &unattached,
            ),
            SessionTrackerAction::AttachUnattachedPane {
                pane: genuinely_unattached_pane.clone(),
                restored_metadata: None,
            }
        );
        assert_eq!(
            resolve_session_tracker_action(
                &SessionTrackerItem::PreviousSession(live_remote_history.clone()),
                &live_sessions,
                &unattached,
            ),
            SessionTrackerAction::FocusLiveSession(SessionId::new(42))
        );
        assert_eq!(
            resolve_session_tracker_action(
                &SessionTrackerItem::PreviousSession(live_local_history.clone()),
                &live_sessions,
                &unattached,
            ),
            SessionTrackerAction::FocusLiveSession(SessionId::new(7))
        );
        assert_eq!(
            resolve_session_tracker_action(
                &SessionTrackerItem::PreviousSession(unattached_matching_history.clone()),
                &live_sessions,
                &unattached,
            ),
            SessionTrackerAction::AttachUnattachedPane {
                pane: genuinely_unattached_pane.clone(),
                restored_metadata: Some(unattached_matching_history.clone()),
            }
        );
        assert_eq!(
            resolve_session_tracker_action(
                &SessionTrackerItem::PreviousSession(closed_history.clone()),
                &live_sessions,
                &unattached,
            ),
            SessionTrackerAction::ReopenClosedSession(closed_history.clone())
        );

        assert_eq!(
            tracker_row_action_label(
                &SessionTrackerItem::UnattachedPane(already_live_unattached_pane),
                true,
            ),
            "Focus"
        );
        assert_eq!(
            tracker_row_action_label(
                &SessionTrackerItem::UnattachedPane(genuinely_unattached_pane.clone()),
                false,
            ),
            "Attach"
        );
        assert_eq!(
            tracker_row_action_label(
                &SessionTrackerItem::PreviousSession(live_remote_history.clone()),
                true,
            ),
            "Focus"
        );
        assert_eq!(
            tracker_row_action_label(
                &SessionTrackerItem::PreviousSession(closed_history.clone()),
                false,
            ),
            "Reopen"
        );

        let state = SessionTrackerState::new_with_live_sessions(
            &[genuinely_unattached_pane],
            &[live_remote_history, closed_history],
            live_sessions,
            10_000,
        );
        assert_eq!(state.ranked_items().len(), 3);
        assert_eq!(
            state.live_session_id_for_item(&state.ranked_items()[0].item),
            None
        );
        assert_eq!(
            state.live_session_id_for_item(&state.ranked_items()[1].item),
            Some(SessionId::new(42))
        );
        assert_eq!(
            state.live_session_id_for_item(&state.ranked_items()[2].item),
            None
        );
        assert!(
            footer_action_hint_for_live(Some(&state.ranked_items()[1]), true)
                .contains("Focus Live Session")
        );
        assert!(
            footer_action_hint_for_live(Some(&state.ranked_items()[0]), false)
                .contains("Attach Live Pane")
        );
        assert!(
            footer_action_hint_for_live(Some(&state.ranked_items()[2]), false)
                .contains("Reopen Session")
        );
    }
}
