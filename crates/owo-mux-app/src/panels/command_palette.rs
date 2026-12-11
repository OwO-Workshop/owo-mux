use std::collections::HashMap;

use gpui::{
    AnyElement, Context, FontWeight, HighlightStyle, MouseButton, ScrollHandle, SharedString,
    StyledText, div, prelude::*, px, rgb, rgba,
};
use owo_mux_core::{
    CockpitController, DEFAULT_MAX_PALETTE_RESULTS, OwOUiSurface, PaletteActionKind,
    PaletteCategory, PaletteInputState, PaletteItem, PaletteItemKind, PalettePrefixFilter,
    RankedPaletteItem, SessionId, ThemeColors, char_indices_to_byte_ranges, rank_palette_items,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::buddies_sliver::{
    ResolvedBuddyVisual, render_buddy_visual, resolve_buddy_visual,
};
use crate::panels::vector_icons::{
    render_document_page_vector_icon, render_helper_terminal_sparkle_icon, render_microphone_icon,
    render_pop_out_icon, render_refresh_icon, render_ticket_stub_icon,
};
use crate::panels::{BuddiesSliverState, status_color};
use crate::theme;

/// Semi-transparent dark scrim behind centered search modals (`~66%` alpha black).
pub(crate) const PALETTE_BACKDROP_RGBA: u32 = 0x0000_00A8;
/// Static shortcut badge displayed in the Command Palette input bar left slot.
pub(crate) const PALETTE_INPUT_BADGE_LABEL: &str = "⌘K";
/// Width in logical pixels of the focused text caret inside centered modal search inputs.
pub(crate) const PALETTE_CARET_WIDTH_PX: f32 = 1.5;
/// Height in logical pixels of the focused text caret inside centered modal search inputs (`text_sm`).
pub(crate) const PALETTE_CARET_HEIGHT_PX: f32 = 15.0;
/// Logical height in pixels of the single-row Command Palette search input and filter header.
const PALETTE_HEADER_HEIGHT_PX: f32 = 46.0;
/// Logical height in pixels of the Command Palette bottom keyboard hint footer.
const PALETTE_FOOTER_HEIGHT_PX: f32 = 30.0;
/// Combined top and bottom 1 px border height on `#command-palette-modal`.
const PALETTE_MODAL_BORDER_Y_PX: f32 = 2.0;
/// Total vertical chrome height reserved by the single-row header, footer, and modal borders.
const PALETTE_MODAL_CHROME_HEIGHT_PX: f32 =
    PALETTE_HEADER_HEIGHT_PX + PALETTE_FOOTER_HEIGHT_PX + PALETTE_MODAL_BORDER_Y_PX;
/// Uniform logical height in pixels of each Command Palette result row.
pub(crate) const PALETTE_ROW_HEIGHT_PX: f32 = 48.0;
/// Vertical gap in logical pixels between consecutive Command Palette result rows.
pub(crate) const PALETTE_ROW_GAP_PX: f32 = 2.0;
/// Top and bottom inner padding in logical pixels inside `#command-palette-results`.
pub(crate) const PALETTE_RESULTS_PAD_Y_PX: f32 = 6.0;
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
/// Logical size in pixels of borderless OwO Buddy sprites inside Omni-Search Session rows.
const PALETTE_BUDDY_ICON_PX: f32 = 22.0;
/// Logical width and height in pixels of the borderless leading icon column in each Omni-Search row.
const PALETTE_LEADING_ICON_SLOT_PX: f32 = 26.0;
/// Left-aligned navigation and prefix legend displayed in the Omni-Search footer bar.
pub(crate) const PALETTE_FOOTER_NAV_LEGEND: &str =
    "↑↓ navigate · ↵ open · type s: / t: / a: / > to filter";

/// Canonical 4-section Omni-Search display order matching Figma `09_omni_search.png`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum OmniSection {
    /// Section 1: live Sessions, unattached panes, closed History, and terminal text snippets.
    Sessions = 0,
    /// Section 2: synced GitHub Tickets.
    Tickets = 1,
    /// Section 3: active/discovered Artifacts and WASM panels.
    Artifacts = 2,
    /// Section 4: built-in Quick Actions, OwO tools, and workspace Suites.
    Actions = 3,
}

impl OmniSection {
    /// Maps a `PaletteCategory` into its canonical 4-section Omni-Search group.
    pub(crate) const fn from_category(category: PaletteCategory) -> Self {
        match category {
            PaletteCategory::Session | PaletteCategory::History | PaletteCategory::TerminalText => {
                Self::Sessions
            }
            PaletteCategory::Ticket => Self::Tickets,
            PaletteCategory::Artifact | PaletteCategory::File => Self::Artifacts,
            PaletteCategory::Action => Self::Actions,
        }
    }

    /// Numbered uppercase section title displayed on the left of each group header.
    pub(crate) const fn number_label(self) -> &'static str {
        match self {
            Self::Sessions => "1 · SESSIONS",
            Self::Tickets => "2 · TICKETS",
            Self::Artifacts => "3 · ARTIFACTS",
            Self::Actions => "4 · ACTIONS",
        }
    }

    /// Role-colored prefix glyph displayed beside the numbered section title.
    pub(crate) const fn prefix_badge(self) -> &'static str {
        match self {
            Self::Sessions => "S:",
            Self::Tickets => "T:",
            Self::Artifacts => "A:",
            Self::Actions => ">",
        }
    }

    /// Right-aligned column header label (`LAST UPDATED` or `SHORTCUT`) for this section.
    pub(crate) const fn right_header(self) -> &'static str {
        match self {
            Self::Sessions | Self::Tickets | Self::Artifacts => "LAST UPDATED",
            Self::Actions => "SHORTCUT",
        }
    }

    /// Semantic role color for the section prefix badge and matching header filter pill prefix.
    pub(crate) const fn prefix_color(
        self,
        colors: ThemeColors,
        accent: PaletteAccentTokens,
    ) -> u32 {
        match self {
            Self::Sessions => accent.text_rgb,
            Self::Tickets => colors.border_accent,
            Self::Artifacts => colors.helper_accent,
            Self::Actions => colors.status_running,
        }
    }
}

/// Clickable capsule prefix filter pill rendered inside the single-row Omni-Search header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PrefixFilterChip {
    /// Stable GPUI element identifier.
    id: &'static str,
    /// Prefix string inserted into the query input (`s: `, `t: `, `a: `, `> `).
    prefix: &'static str,
    /// Role-colored leading prefix glyph rendered inside the capsule pill.
    prefix_display: &'static str,
    /// Trailing category name rendered inside the capsule pill.
    name: &'static str,
    /// Combined human-readable label for unit assertions (`s: Sessions`, `t: Tickets`, `a: Artifacts`, `> Actions`).
    label: &'static str,
    /// Corresponding `PalettePrefixFilter` variant highlighted when active.
    filter: PalettePrefixFilter,
    /// Matching `OmniSection` providing the role-colored prefix accent.
    section: OmniSection,
}

/// Ordered capsule prefix filter pills offered in the single-row Omni-Search header.
const PREFIX_FILTER_CHIPS: [PrefixFilterChip; 4] = [
    PrefixFilterChip {
        id: "palette-filter-sessions",
        prefix: "s: ",
        prefix_display: "s:",
        name: "Sessions",
        label: "s: Sessions",
        filter: PalettePrefixFilter::Sessions,
        section: OmniSection::Sessions,
    },
    PrefixFilterChip {
        id: "palette-filter-tickets",
        prefix: "t: ",
        prefix_display: "t:",
        name: "Tickets",
        label: "t: Tickets",
        filter: PalettePrefixFilter::Tickets,
        section: OmniSection::Tickets,
    },
    PrefixFilterChip {
        id: "palette-filter-artifacts",
        prefix: "a: ",
        prefix_display: "a:",
        name: "Artifacts",
        label: "a: Artifacts",
        filter: PalettePrefixFilter::Artifacts,
        section: OmniSection::Artifacts,
    },
    PrefixFilterChip {
        id: "palette-filter-commands",
        prefix: "> ",
        prefix_display: ">",
        name: "Actions",
        label: "> Actions",
        filter: PalettePrefixFilter::Commands,
        section: OmniSection::Actions,
    },
];

/// Live UI state for the open Cmd+K fuzzy search & command palette modal.
pub(crate) struct CommandPaletteState {
    /// Pure-Rust query editor and row-selection state machine.
    pub(crate) input: PaletteInputState,
    /// GPUI scroll handle keeping the highlighted result row scrolled into view during keyboard navigation.
    pub(crate) scroll_handle: ScrollHandle,
    /// Candidate buffer holding Commands, Sessions, Artifacts, Tickets, History, and TerminalText snapshots.
    items: Vec<PaletteItem>,
    /// Cached ranked result list grouped in canonical 4-section Omni-Search order (`Sessions -> Tickets -> Artifacts -> Actions`).
    ranked_results: Vec<RankedPaletteItem>,
    /// Pre-resolved OwO Buddy visuals keyed by live `SessionId` for borderless Session row icons.
    session_buddy_sprites: HashMap<SessionId, ResolvedBuddyVisual>,
}

impl CommandPaletteState {
    /// Creates an open Command Palette preloaded with `items`.
    pub(crate) fn new(items: Vec<PaletteItem>) -> Self {
        let mut state = Self {
            input: PaletteInputState::new(),
            scroll_handle: ScrollHandle::new(),
            items,
            ranked_results: Vec::new(),
            session_buddy_sprites: HashMap::new(),
        };
        state.refresh_ranking();
        state
    }

    /// Populates pre-resolved OwO Buddy sprites for live Sessions so Omni-Search Session rows render borderless Buddy icons.
    pub(crate) fn populate_session_buddy_sprites(
        &mut self,
        controller: &CockpitController,
        buddies: &mut BuddiesSliverState,
        now_ms: u64,
    ) {
        let projected = buddies.controller.project_buddies(controller, now_ms);
        self.session_buddy_sprites.clear();
        for buddy in &projected {
            if let Some(visual) = resolve_buddy_visual(buddy, &mut buddies.sprites) {
                self.session_buddy_sprites.insert(buddy.session_id, visual);
            }
        }
    }

    /// Returns the currently ranked palette rows in 4-section Omni-Search order ready for rendering or execution.
    pub(crate) fn ranked_results(&self) -> &[RankedPaletteItem] {
        &self.ranked_results
    }

    /// Returns the currently highlighted `RankedPaletteItem`, if any.
    pub(crate) fn selected_item(&self) -> Option<&RankedPaletteItem> {
        self.ranked_results.get(self.input.selected_index())
    }

    /// Recomputes `ranked_results` from `self.items` and stably partitions them into the 4 canonical Omni-Search sections.
    pub(crate) fn refresh_ranking(&mut self) {
        let mut ranked =
            rank_palette_items(self.input.query(), &self.items, DEFAULT_MAX_PALETTE_RESULTS);
        ranked.sort_by_key(|entry| OmniSection::from_category(entry.item.category));
        self.ranked_results = ranked;
        self.input.clamp_selection(self.ranked_results.len());
    }

    /// Scrolls the GPUI result list so the currently selected row (accounting for section headers) remains visible.
    pub(crate) fn scroll_selected_into_view(&self) {
        if !self.ranked_results.is_empty() {
            let child_index =
                visual_child_index_for_row(&self.ranked_results, self.input.selected_index());
            self.scroll_handle.scroll_to_item(child_index);
        }
    }

    /// Toggles a leading prefix filter (`s: `, `t: `, `a: `, `> `, or `All`) while preserving any already-typed terms.
    pub(crate) fn toggle_prefix_filter(&mut self, prefix: &str, filter: PalettePrefixFilter) {
        let parsed = self.input.parsed_query();
        let terms = parsed.terms.to_string();
        if filter == PalettePrefixFilter::All || parsed.filter == filter {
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

/// Computes the child element index inside `#command-palette-results` for `row_idx`, accounting for preceding section headers.
pub(crate) fn visual_child_index_for_row(ranked: &[RankedPaletteItem], row_idx: usize) -> usize {
    let clamped = row_idx.min(ranked.len().saturating_sub(1));
    let mut headers_before = 0usize;
    let mut prev_section: Option<OmniSection> = None;
    for entry in ranked.iter().take(clamped.saturating_add(1)) {
        let section = OmniSection::from_category(entry.item.category);
        if prev_section != Some(section) {
            headers_before = headers_before.saturating_add(1);
            prev_section = Some(section);
        }
    }
    clamped.saturating_add(headers_before)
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

/// Snaps the results viewport height to an exact integer number of `PALETTE_ROW_HEIGHT_PX` rows
/// plus vertical padding so the bottom visible row is never sliced in half above the footer.
pub(crate) fn compute_results_max_height_px(modal_max_height_px: f32) -> f32 {
    let budget = (modal_max_height_px - PALETTE_MODAL_CHROME_HEIGHT_PX).max(0.0);
    let min_one_row = PALETTE_ROW_HEIGHT_PX + 2.0 * PALETTE_RESULTS_PAD_Y_PX;
    if budget < min_one_row {
        return budget.max(PALETTE_ROW_HEIGHT_PX);
    }
    let row_stride = PALETTE_ROW_HEIGHT_PX + PALETTE_ROW_GAP_PX;
    let visible_rows = ((budget - 2.0 * PALETTE_RESULTS_PAD_Y_PX + PALETTE_ROW_GAP_PX)
        / row_stride)
        .floor()
        .max(1.0);
    visible_rows * PALETTE_ROW_HEIGHT_PX
        + (visible_rows - 1.0) * PALETTE_ROW_GAP_PX
        + 2.0 * PALETTE_RESULTS_PAD_Y_PX
}

/// Resolved OwO Brass accent colors for Command Palette chrome, active chips, caret, and selected rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PaletteAccentTokens {
    /// Translucent Brass border used on the modal card, `⌘K` badge, and active/hovered prefix chips.
    pub(crate) border_rgba: u32,
    /// Soft Brass tint used on active prefix chips, `⌘K` badge, and the selected result row.
    pub(crate) soft_fill_rgba: u32,
    /// Solid primary Brass accent used for the text caret and selected-row leading accent bar.
    pub(crate) primary_rgb: u32,
    /// WCAG-AA contrasting Brass foreground used for active chip labels and fuzzy-match highlights.
    pub(crate) text_rgb: u32,
}

/// Resolves OwO Brass accent tokens for the Command Palette from `colors`.
pub(crate) fn palette_accent_tokens(colors: ThemeColors) -> PaletteAccentTokens {
    PaletteAccentTokens {
        border_rgba: theme::accent_card_border_rgba(colors),
        soft_fill_rgba: theme::accent_soft_rgba(colors),
        primary_rgb: colors.accent_primary,
        text_rgb: theme::contrasting_accent_fg(colors, colors.bg_panel),
    }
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

/// Formats the right-aligned match count and canonical 4-section order legend for the Omni-Search footer.
pub(crate) fn footer_match_legend(match_count: usize) -> String {
    let noun = if match_count == 1 { "match" } else { "matches" };
    format!("{match_count} {noun} · Sessions → Tickets → Artifacts → Actions")
}

/// Renders the borderless leading OwO Buddy sprite or Figma Page 17.2 vector icon for a Command Palette row.
fn render_row_leading_icon(
    kind: &PaletteItemKind,
    session_buddy_sprites: &HashMap<SessionId, ResolvedBuddyVisual>,
    colors: ThemeColors,
    accent: PaletteAccentTokens,
) -> AnyElement {
    let inner: AnyElement = match kind {
        PaletteItemKind::Session {
            session_id, status, ..
        } => {
            let dot_hex = status_color(*status, colors);
            if let Some(visual) = session_buddy_sprites.get(session_id) {
                div()
                    .relative()
                    .size(px(PALETTE_LEADING_ICON_SLOT_PX))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(render_buddy_visual(visual, PALETTE_BUDDY_ICON_PX, colors))
                    .child(
                        div()
                            .absolute()
                            .bottom_0()
                            .right_0()
                            .size(px(PALETTE_STATUS_DOT_PX))
                            .rounded_full()
                            .bg(rgb(dot_hex))
                            .border_1()
                            .border_color(rgb(colors.bg_panel)),
                    )
                    .into_any_element()
            } else {
                div()
                    .size(px(PALETTE_STATUS_DOT_PX))
                    .rounded_full()
                    .bg(rgb(dot_hex))
                    .into_any_element()
            }
        }
        PaletteItemKind::AttachUnattachedPane(_) => {
            render_helper_terminal_sparkle_icon(colors.status_running, 16.0)
        }
        PaletteItemKind::ReopenSession(_) => render_refresh_icon(colors.context_warn, 15.0),
        PaletteItemKind::TerminalText { .. } => {
            render_helper_terminal_sparkle_icon(colors.terminal_fg, 16.0)
        }
        PaletteItemKind::Ticket { .. } => render_ticket_stub_icon(accent.text_rgb, 16.0),
        PaletteItemKind::Artifact(_) => {
            render_document_page_vector_icon(colors.text_secondary, 16.0)
        }
        PaletteItemKind::File { .. } => {
            render_document_page_vector_icon(colors.border_accent, 16.0)
        }
        PaletteItemKind::Action(action_kind) => match action_kind {
            PaletteActionKind::OpenUiSurface(OwOUiSurface::Speak) => {
                render_microphone_icon(colors.status_running, 16.0)
            }
            PaletteActionKind::OpenUiSurface(_) => {
                render_pop_out_icon(colors.status_running, 15.0)
            }
            PaletteActionKind::LaunchSuite { .. } => {
                render_pop_out_icon(colors.helper_accent, 15.0)
            }
            PaletteActionKind::RefreshTickets => render_refresh_icon(colors.text_secondary, 15.0),
            _ => div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(accent.text_rgb))
                .child(">")
                .into_any_element(),
        },
    };

    div()
        .w(px(PALETTE_LEADING_ICON_SLOT_PX))
        .h(px(PALETTE_LEADING_ICON_SLOT_PX))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(inner)
        .into_any_element()
}

/// Renders one numbered Omni-Search section header (`1 · SESSIONS S:` .. `4 · ACTIONS >`) with right-aligned column label.
fn render_section_header(
    section: OmniSection,
    is_first: bool,
    colors: ThemeColors,
    accent: PaletteAccentTokens,
) -> AnyElement {
    let prefix_color = section.prefix_color(colors, accent);
    div()
        .id(SharedString::from(format!(
            "palette-section-{}",
            section as u8
        )))
        .w_full()
        .flex_shrink_0()
        .px_2p5()
        .pt(px(if is_first { 2.0 } else { 8.0 }))
        .pb(px(3.0))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_muted))
                        .child(section.number_label()),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(12.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(prefix_color))
                        .child(section.prefix_badge()),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(10.0))
                .line_height(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.text_muted))
                .child(section.right_header()),
        )
        .into_any_element()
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
    let results_max_height_px = compute_results_max_height_px(modal_max_height_px);
    let accent = palette_accent_tokens(colors);
    let query_text = state.input.query().to_string();
    let query_is_empty = query_text.is_empty();
    let selected_all = state.input.is_all_selected();
    let parsed_query = state.input.parsed_query();
    let parsed_filter = parsed_query.filter;
    let parsed_terms_empty = parsed_query.terms.is_empty();
    let selected_idx = state.input.selected_index();
    let match_legend = footer_match_legend(state.ranked_results.len());

    let all_is_active = parsed_filter == PalettePrefixFilter::All;
    let mut filter_pills = div().flex_shrink_0().flex().items_center().gap_1().child(
        div()
            .id("palette-filter-all")
            .px_2()
            .py_0p5()
            .rounded(px(10.0))
            .cursor_pointer()
            .border_1()
            .border_color(if all_is_active {
                rgba(accent.border_rgba)
            } else {
                rgb(colors.border_subtle)
            })
            .bg(if all_is_active {
                rgba(accent.soft_fill_rgba)
            } else {
                rgb(colors.bg_surface)
            })
            .hover(|style| {
                style
                    .bg(rgb(colors.bg_surface_hover))
                    .border_color(rgba(accent.border_rgba))
            })
            .text_size(px(11.0))
            .line_height(px(14.0))
            .font_weight(if all_is_active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(if all_is_active {
                rgb(accent.text_rgb)
            } else {
                rgb(colors.text_secondary)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, _window, cx| {
                    cx.stop_propagation();
                    shell.toggle_command_palette_prefix("", PalettePrefixFilter::All, cx);
                }),
            )
            .child("All"),
    );

    for chip in PREFIX_FILTER_CHIPS {
        let is_active = parsed_filter == chip.filter;
        let prefix = chip.prefix;
        let filter = chip.filter;
        let prefix_color = chip.section.prefix_color(colors, accent);
        filter_pills = filter_pills.child(
            div()
                .id(chip.id)
                .px_2()
                .py_0p5()
                .rounded(px(10.0))
                .cursor_pointer()
                .border_1()
                .border_color(if is_active {
                    rgba(accent.border_rgba)
                } else {
                    rgb(colors.border_subtle)
                })
                .bg(if is_active {
                    rgba(accent.soft_fill_rgba)
                } else {
                    rgb(colors.bg_surface)
                })
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .border_color(rgba(accent.border_rgba))
                })
                .flex()
                .items_center()
                .gap_1()
                .text_size(px(11.0))
                .line_height(px(14.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, _window, cx| {
                        cx.stop_propagation();
                        shell.toggle_command_palette_prefix(prefix, filter, cx);
                    }),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(prefix_color))
                        .child(chip.prefix_display),
                )
                .child(
                    div()
                        .font_weight(if is_active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_active {
                            rgb(accent.text_rgb)
                        } else {
                            rgb(colors.text_secondary)
                        })
                        .child(chip.name),
                ),
        );
    }

    let mut results_list = div()
        .id("command-palette-results")
        .max_h(px(results_max_height_px))
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&state.scroll_handle)
        .px_2()
        .py(px(PALETTE_RESULTS_PAD_Y_PX))
        .flex()
        .flex_col()
        .gap(px(PALETTE_ROW_GAP_PX));

    if state.ranked_results.is_empty() {
        let empty_copy = if parsed_filter == PalettePrefixFilter::TerminalText && parsed_terms_empty
        {
            "No captured terminal text in open Sessions.".to_string()
        } else if query_is_empty {
            "No Sessions, Tickets, Artifacts, or Actions available.".to_string()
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
        let mut current_section: Option<OmniSection> = None;
        for (idx, ranked) in state.ranked_results.iter().enumerate() {
            let section = OmniSection::from_category(ranked.item.category);
            if current_section != Some(section) {
                let is_first = current_section.is_none();
                results_list =
                    results_list.child(render_section_header(section, is_first, colors, accent));
                current_section = Some(section);
            }

            let is_selected = idx == selected_idx;
            let title_styled = render_highlighted_text(
                &ranked.item.title,
                &ranked.title_matched_indices,
                accent.text_rgb,
            );
            let subtitle_styled = (!ranked.item.subtitle.is_empty()).then(|| {
                render_highlighted_text(
                    &ranked.item.subtitle,
                    &ranked.subtitle_matched_indices,
                    accent.text_rgb,
                )
            });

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

            let leading_icon = render_row_leading_icon(
                &ranked.item.kind,
                &state.session_buddy_sprites,
                colors,
                accent,
            );

            let mut trailing_cluster = div().flex_shrink_0().flex().items_center().gap_1p5();
            if let Some((tag, tag_color)) = trailing_tag {
                trailing_cluster = trailing_cluster.child(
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
                );
            }
            if is_selected {
                trailing_cluster = trailing_cluster.child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgba(accent.border_rgba))
                        .text_xs()
                        .text_color(rgb(accent.text_rgb))
                        .child("↵"),
                );
            }

            let row = div()
                .id(SharedString::from(format!("palette-row-{idx}")))
                .w_full()
                .h(px(PALETTE_ROW_HEIGHT_PX))
                .flex_shrink_0()
                .px_2p5()
                .rounded_md()
                .cursor_pointer()
                .border_1()
                .border_color(if is_selected {
                    rgba(accent.border_rgba)
                } else {
                    rgba(0x0000_0000)
                })
                .bg(if is_selected {
                    rgba(accent.soft_fill_rgba)
                } else {
                    rgba(0x0000_0000)
                })
                .when(!is_selected, |el| {
                    el.hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                })
                .flex()
                .items_center()
                .justify_between()
                .gap_2p5()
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
                        .gap_2p5()
                        .child(leading_icon)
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
                .when(trailing_tag.is_some() || is_selected, |el| {
                    el.child(trailing_cluster)
                });

            results_list = results_list.child(row);
        }
    }

    let modal_card = div()
        .id("command-palette-modal")
        .w(px(modal_width_px))
        .max_h(px(modal_max_height_px))
        .rounded_lg()
        .bg(rgb(colors.bg_panel))
        .border_1()
        .border_color(rgba(accent.border_rgba))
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
                .h(px(PALETTE_HEADER_HEIGHT_PX))
                .px_3()
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id("command-palette-shortcut-badge")
                        .flex_shrink_0()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(accent.text_rgb))
                        .child(PALETTE_INPUT_BADGE_LABEL),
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
                                    .bg(rgb(accent.primary_rgb)),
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
                                } else if selected_all {
                                    rgb(crate::theme::contrasting_foreground_for_bg(
                                        colors.accent_primary,
                                    ))
                                } else {
                                    rgb(colors.text_primary)
                                })
                                .child(if query_is_empty {
                                    "Search…".to_string()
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
                                    .bg(rgb(accent.primary_rgb)),
                            )
                        }),
                )
                .child(filter_pills)
                .child(
                    div()
                        .id("command-palette-close-pill")
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .text_size(px(10.0))
                        .line_height(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_muted))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, window, cx| {
                                cx.stop_propagation();
                                shell.close_command_palette(window, cx);
                            }),
                        )
                        .child("ESC"),
                ),
        )
        .child(results_list)
        .child(
            div()
                .flex_shrink_0()
                .h(px(PALETTE_FOOTER_HEIGHT_PX))
                .px_3()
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
                        .text_size(px(11.0))
                        .line_height(px(14.0))
                        .text_color(rgb(colors.text_muted))
                        .child(PALETTE_FOOTER_NAV_LEGEND),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_size(px(11.0))
                        .line_height(px(14.0))
                        .text_color(rgb(colors.text_muted))
                        .child(match_legend),
                ),
        );

    div()
        .id("command-palette-backdrop")
        .occlude()
        .absolute()
        .inset_0()
        .size_full()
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
        HostId, PaletteActionKind, PaletteArtifactAction, PaletteCategory, PaletteItem,
        PaletteItemKind, PalettePrefixFilter, SessionId, SessionStatus, ThemeColors, ThemePreset,
        TicketId,
    };

    use super::{
        CommandPaletteState, OmniSection, PALETTE_BACKDROP_RGBA, PALETTE_FOOTER_NAV_LEGEND,
        PALETTE_INPUT_BADGE_LABEL, PALETTE_MODAL_CHROME_HEIGHT_PX, PALETTE_RESULTS_PAD_Y_PX,
        PALETTE_ROW_GAP_PX, PALETTE_ROW_HEIGHT_PX, PREFIX_FILTER_CHIPS, compute_palette_dimensions,
        compute_results_max_height_px, footer_match_legend, palette_accent_tokens,
        visual_child_index_for_row,
    };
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
    fn palette_chips_match_figma_four_capsules_and_state_groups_four_sections_in_order() {
        let chip_labels: Vec<&str> = PREFIX_FILTER_CHIPS.iter().map(|chip| chip.label).collect();
        assert_eq!(
            chip_labels,
            vec!["s: Sessions", "t: Tickets", "a: Artifacts", "> Actions"],
            "header capsules must match Figma Omni-Search order (s:, t:, a:, > Actions) without `$ Text`"
        );

        let items = vec![
            PaletteItem {
                id: "file:ignored".into(),
                category: PaletteCategory::File,
                title: "src/lib.rs".into(),
                subtitle: "local · repo".into(),
                keywords: "audit".into(),
                shortcut: None,
                default_priority: 0,
                kind: PaletteItemKind::File {
                    host_id: HostId::new("local"),
                    root_dir: "/repo".into(),
                    relative_path: "src/lib.rs".into(),
                    is_remote: false,
                },
            },
            PaletteItem {
                id: "artifact:discovered".into(),
                category: PaletteCategory::Artifact,
                title: "Audit Report".into(),
                subtitle: "local · /workspace/audit.html".into(),
                keywords: "artifact html".into(),
                shortcut: None,
                default_priority: 0,
                kind: PaletteItemKind::Artifact(PaletteArtifactAction::OpenDiscovered {
                    session_id: SessionId::new(1),
                    dedup_key: "file:/workspace/audit.html".into(),
                }),
            },
            PaletteItem {
                id: "ticket:102".into(),
                category: PaletteCategory::Ticket,
                title: "#102 Audit Gate".into(),
                subtitle: "owner/repo · ready".into(),
                keywords: "ticket audit".into(),
                shortcut: None,
                default_priority: 0,
                kind: PaletteItemKind::Ticket {
                    ticket_id: TicketId::new("owner/repo#102"),
                    linked_session_id: None,
                },
            },
            PaletteItem {
                id: "session:1".into(),
                category: PaletteCategory::Session,
                title: "audit-worker".into(),
                subtitle: "local · working".into(),
                keywords: "session".into(),
                shortcut: None,
                default_priority: 0,
                kind: PaletteItemKind::Session {
                    session_id: SessionId::new(1),
                    status: SessionStatus::Running,
                    is_active: true,
                },
            },
            PaletteItem {
                id: "action:new".into(),
                category: PaletteCategory::Action,
                title: "New Session".into(),
                subtitle: "Quick Action".into(),
                keywords: "audit".into(),
                shortcut: Some("⌘N"),
                default_priority: 0,
                kind: PaletteItemKind::Action(PaletteActionKind::NewSession),
            },
        ];

        let mut state = CommandPaletteState::new(items);
        let default_categories: Vec<PaletteCategory> = state
            .ranked_results()
            .iter()
            .map(|entry| entry.item.category)
            .collect();
        assert_eq!(
            default_categories,
            vec![
                PaletteCategory::Session,
                PaletteCategory::Artifact,
                PaletteCategory::Action,
            ],
            "empty query must group available categories in Omni-Search order (Sessions -> Artifacts -> Actions) and exclude Files"
        );

        state.input.set_query("audit");
        state.refresh_ranking();
        let search_categories: Vec<PaletteCategory> = state
            .ranked_results()
            .iter()
            .map(|entry| entry.item.category)
            .collect();
        assert_eq!(
            search_categories,
            vec![
                PaletteCategory::Session,
                PaletteCategory::Ticket,
                PaletteCategory::Artifact,
                PaletteCategory::Action,
            ],
            "non-empty query must group into strict 4-section order (Sessions -> Tickets -> Artifacts -> Actions)"
        );
        assert_eq!(
            visual_child_index_for_row(state.ranked_results(), 0),
            1,
            "first row sits directly below section 1 header"
        );
        assert_eq!(
            visual_child_index_for_row(state.ranked_results(), 3),
            7,
            "fourth row in fourth distinct section accounts for all four section headers"
        );

        state.toggle_prefix_filter("s: ", PalettePrefixFilter::Sessions);
        assert_eq!(state.input.query(), "s: audit");
        assert_eq!(state.ranked_results().len(), 1);
        assert_eq!(
            state.ranked_results()[0].item.category,
            PaletteCategory::Session
        );

        state.toggle_prefix_filter("", PalettePrefixFilter::All);
        assert_eq!(state.input.query(), "audit");
        assert_eq!(state.ranked_results().len(), 4);

        state.toggle_prefix_filter("a: ", PalettePrefixFilter::Artifacts);
        assert_eq!(state.input.query(), "a: audit");
        assert_eq!(state.ranked_results().len(), 1);
        assert_eq!(
            state.ranked_results()[0].item.category,
            PaletteCategory::Artifact
        );

        state.toggle_prefix_filter("a: ", PalettePrefixFilter::Artifacts);
        assert_eq!(state.input.query(), "audit");

        assert_eq!(OmniSection::Sessions.number_label(), "1 · SESSIONS");
        assert_eq!(OmniSection::Sessions.prefix_badge(), "S:");
        assert_eq!(OmniSection::Sessions.right_header(), "LAST UPDATED");
        assert_eq!(OmniSection::Tickets.number_label(), "2 · TICKETS");
        assert_eq!(OmniSection::Tickets.prefix_badge(), "T:");
        assert_eq!(OmniSection::Tickets.right_header(), "LAST UPDATED");
        assert_eq!(OmniSection::Artifacts.number_label(), "3 · ARTIFACTS");
        assert_eq!(OmniSection::Artifacts.prefix_badge(), "A:");
        assert_eq!(OmniSection::Artifacts.right_header(), "LAST UPDATED");
        assert_eq!(OmniSection::Actions.number_label(), "4 · ACTIONS");
        assert_eq!(OmniSection::Actions.prefix_badge(), ">");
        assert_eq!(OmniSection::Actions.right_header(), "SHORTCUT");

        assert!(PALETTE_FOOTER_NAV_LEGEND.contains("↑↓ navigate"));
        assert!(PALETTE_FOOTER_NAV_LEGEND.contains("type s: / t: / a: / > to filter"));
        assert_eq!(
            footer_match_legend(1),
            "1 match · Sessions → Tickets → Artifacts → Actions"
        );
        assert_eq!(
            footer_match_legend(8),
            "8 matches · Sessions → Tickets → Artifacts → Actions"
        );
    }

    #[test]
    fn palette_state_supports_terminal_text_query_without_header_chip() {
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
                    session_id: SessionId::new(7),
                },
            },
        ];

        assert!(
            !PREFIX_FILTER_CHIPS
                .iter()
                .any(|chip| chip.filter == PalettePrefixFilter::TerminalText),
            "command palette header must omit the legacy `$ Text` filter pill"
        );

        let mut state = CommandPaletteState::new(static_items);
        assert_eq!(
            state.ranked_results().len(),
            1,
            "empty All mode must keep TerminalText hidden"
        );
        assert_eq!(
            state.ranked_results()[0].item.category,
            PaletteCategory::Action
        );

        state.toggle_prefix_filter("$ ", PalettePrefixFilter::TerminalText);
        assert_eq!(state.input.query(), "$ ");
        assert_eq!(state.ranked_results().len(), 1);
        assert_eq!(
            state.ranked_results()[0].item.category,
            PaletteCategory::TerminalText
        );

        state.toggle_prefix_filter("$ ", PalettePrefixFilter::TerminalText);
        assert_eq!(state.input.query(), "");

        state.input.set_query("E0308");
        state.refresh_ranking();
        assert_eq!(state.ranked_results().len(), 1);
        assert_eq!(
            state.ranked_results()[0].item.kind,
            PaletteItemKind::TerminalText {
                session_id: SessionId::new(7),
            }
        );
    }

    #[test]
    fn results_viewport_height_snaps_to_exact_integer_rows_without_clipping() {
        for modal_max_height in [
            theme::COMMAND_PALETTE_MAX_HEIGHT_PX,
            400.0,
            320.0,
            240.0,
            220.0,
        ] {
            let results_h = compute_results_max_height_px(modal_max_height);
            assert!(
                results_h + PALETTE_MODAL_CHROME_HEIGHT_PX <= modal_max_height,
                "results ({results_h}) + chrome ({PALETTE_MODAL_CHROME_HEIGHT_PX}) must fit inside {modal_max_height}"
            );
            let inner = results_h - 2.0 * PALETTE_RESULTS_PAD_Y_PX;
            let row_stride = PALETTE_ROW_HEIGHT_PX + PALETTE_ROW_GAP_PX;
            let row_count = (inner + PALETTE_ROW_GAP_PX) / row_stride;
            assert!(
                (row_count - row_count.round()).abs() < 1e-4 && row_count >= 1.0,
                "modal_max_height={modal_max_height} snapped to non-integer row count {row_count}"
            );
        }
        assert_eq!(
            compute_results_max_height_px(theme::COMMAND_PALETTE_MAX_HEIGHT_PX),
            7.0 * PALETTE_ROW_HEIGHT_PX + 6.0 * PALETTE_ROW_GAP_PX + 2.0 * PALETTE_RESULTS_PAD_Y_PX
        );
    }

    #[test]
    fn palette_visual_parity_uses_brass_tokens_static_cmd_k_badge_and_dimming_scrim() {
        assert_eq!(PALETTE_INPUT_BADGE_LABEL, "⌘K");
        assert_eq!(
            PALETTE_BACKDROP_RGBA & 0xFFFF_FF00,
            0x0000_0000,
            "backdrop scrim must be black"
        );
        let scrim_alpha = PALETTE_BACKDROP_RGBA & 0xFF;
        assert!(
            (0x99..0xFF).contains(&scrim_alpha),
            "backdrop scrim alpha {scrim_alpha:#x} must visibly dim underlying content without being opaque"
        );

        let brass_colors = ThemeColors::from_preset(ThemePreset::OwoBrass);
        let tokens = palette_accent_tokens(brass_colors);
        assert_eq!(
            tokens.border_rgba,
            theme::accent_card_border_rgba(brass_colors)
        );
        assert_eq!(tokens.soft_fill_rgba, theme::accent_soft_rgba(brass_colors));
        assert_eq!(tokens.primary_rgb, brass_colors.accent_primary);
        assert_ne!(tokens.primary_rgb, brass_colors.border_accent);
        assert_eq!(
            tokens.text_rgb,
            theme::contrasting_accent_fg(brass_colors, brass_colors.bg_panel)
        );
    }
}
