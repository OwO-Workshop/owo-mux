use gpui::{div, prelude::*, px, rgb};

use crate::theme;

/// Renders the collapsible Right Tickets placeholder Panel ready for `TicketSource`.
pub(crate) fn render_tickets_panel() -> impl IntoElement {
    div()
        .flex_shrink_0()
        .w(px(theme::TICKETS_PANEL_WIDTH_PX))
        .h_full()
        .flex()
        .flex_col()
        .bg(rgb(theme::BG_PANEL))
        .border_l_1()
        .border_color(rgb(theme::BORDER_SUBTLE))
        .child(
            div()
                .flex_shrink_0()
                .h(px(theme::BUDDIES_SLIVER_HEIGHT_PX))
                .px_3()
                .flex()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(rgb(theme::BORDER_SUBTLE))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(theme::TEXT_PRIMARY))
                        .child("Tickets"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("⌘B / ⌘⇧T"),
                ),
        )
        .child(
            div()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(rgb(theme::BG_SURFACE))
                        .border_1()
                        .border_color(rgb(theme::BORDER_SUBTLE))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::TEXT_PRIMARY))
                                .child("Tickets Panel Slot Ready"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_SECONDARY))
                                .child(
                                    "GitHub Issues Frontier / Active / Blocked queue and 1-click worktree Dispatch connect here via TicketSource.",
                                ),
                        ),
                ),
        )
}
