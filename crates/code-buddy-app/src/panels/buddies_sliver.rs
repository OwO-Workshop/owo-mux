use code_buddy_core::{CockpitController, PanelSlot};
use gpui::{Context, MouseButton, SharedString, div, prelude::*, px, rgb};

use crate::cockpit_shell::CockpitShell;
use crate::panels::status_color;
use crate::theme;

/// Renders the Top-Middle Animal Buddies placeholder sliver plus Keep Alive and Tickets toggle slots.
pub(crate) fn render_buddies_sliver_panel(
    controller: &CockpitController,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let active_id = controller.active_session_id();
    let tickets_visible = controller.is_panel_visible(PanelSlot::Tickets);
    let keep_alive_label = if controller.keep_alive().enabled {
        "Keep Alive: On"
    } else {
        "Keep Alive: Off"
    };

    let mut buddy_strip = div()
        .id("buddies-strip-scroll")
        .flex()
        .items_center()
        .gap_2()
        .flex_1()
        .min_w_0()
        .overflow_x_scroll();

    for session in controller.sessions() {
        let session_id = session.id;
        let is_active = active_id == Some(session_id);
        let buddy_label = controller
            .buddy_for_session(session_id)
            .map_or("Buddy", |buddy| buddy.species.label());

        buddy_strip = buddy_strip.child(
            div()
                .id(SharedString::from(format!(
                    "buddy-pill-{}",
                    session_id.raw()
                )))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_1p5()
                .px_2p5()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .border_1()
                .border_color(if is_active {
                    rgb(theme::BORDER_ACCENT)
                } else {
                    rgb(theme::BORDER_SUBTLE)
                })
                .bg(if is_active {
                    rgb(theme::BG_SURFACE_ACTIVE)
                } else {
                    rgb(theme::BG_SURFACE)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, window, cx| {
                        shell.focus_session_by_id(session_id, window, cx);
                    }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .size(px(theme::BUDDY_STATUS_DOT_PX))
                        .rounded_full()
                        .bg(rgb(status_color(session.status))),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(theme::TEXT_PRIMARY))
                        .child(buddy_label),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_SECONDARY))
                        .child(session.title.clone()),
                ),
        );
    }

    if controller.sessions().is_empty() {
        buddy_strip = buddy_strip.child(
            div()
                .text_xs()
                .text_color(rgb(theme::TEXT_MUTED))
                .child("Animal Buddies Sliver — spawn a Session to meet your Buddy"),
        );
    }

    div()
        .flex_shrink_0()
        .h(px(theme::BUDDIES_SLIVER_HEIGHT_PX))
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .px_3()
        .bg(rgb(theme::BG_PANEL))
        .border_b_1()
        .border_color(rgb(theme::BORDER_SUBTLE))
        .child(buddy_strip)
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(theme::BG_SURFACE))
                        .border_1()
                        .border_color(rgb(theme::BORDER_SUBTLE))
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(keep_alive_label),
                )
                .child(
                    div()
                        .id("toggle-tickets-panel")
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(if tickets_visible {
                            rgb(theme::BG_SURFACE_ACTIVE)
                        } else {
                            rgb(theme::BG_SURFACE)
                        })
                        .border_1()
                        .border_color(rgb(theme::BORDER_SUBTLE))
                        .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
                        .text_xs()
                        .text_color(rgb(theme::TEXT_PRIMARY))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, _window, cx| {
                                shell.toggle_tickets_panel(cx);
                            }),
                        )
                        .child(if tickets_visible {
                            "Hide Tickets"
                        } else {
                            "Show Tickets"
                        }),
                ),
        )
}
