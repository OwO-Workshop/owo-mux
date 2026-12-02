mod ambient_sliver;
mod artifact_webview;
mod buddies_sliver;
mod sidebar;
mod tickets;

use code_buddy_core::{
    CockpitController, RightDrawerTab, SessionStatus, ThemeColors, WebViewBounds,
};
use gpui::{Context, FontWeight, MouseButton, div, prelude::*, px, rgb};
use wry::Rect;
use wry::dpi::{LogicalPosition, LogicalSize};

use crate::cockpit_shell::CockpitShell;
use crate::theme;

pub(crate) use ambient_sliver::{AmbientFooterProps, AmbientSliverHost, render_ambient_sliver};
pub(crate) use artifact_webview::{
    ArtifactInputAction, ArtifactInputState, ArtifactPanelHost, render_artifact_tab_content,
};
pub(crate) use buddies_sliver::{
    BuddiesSliverState, KeepAlivePanelProps, render_keep_alive_popover,
};
pub(crate) use sidebar::render_sidebar_panel;
pub(crate) use tickets::{TicketsPanelState, render_tickets_tab_content};

/// Diameter in logical pixels of the live active-artifact indicator dot on the Artifacts tab pill (6 px matches `TICKET_STATUS_DOT_PX` alongside `text_xs` labels).
const ARTIFACT_ACTIVE_DOT_PX: f32 = 6.0;

/// Converts validated logical `WebViewBounds` into a `wry::Rect` shared by docked `WKWebView` hosts (`RULE-027`).
pub(super) fn to_wry_rect(bounds: WebViewBounds) -> Rect {
    Rect {
        position: LogicalPosition::new(f64::from(bounds.x), f64::from(bounds.y)).into(),
        size: LogicalSize::new(f64::from(bounds.width), f64::from(bounds.height)).into(),
    }
}

/// Maps a `SessionStatus` to its corresponding RGB hex color from `ThemeColors`.
pub(crate) const fn status_color(status: SessionStatus, colors: ThemeColors) -> u32 {
    match status {
        SessionStatus::Running => colors.status_running,
        SessionStatus::NeedsAttention => colors.status_attention,
        SessionStatus::Stopped => colors.status_stopped,
        SessionStatus::Error => colors.status_error,
    }
}

/// Bundled state passed into `render_right_drawer` for the unified collapsible right-hand drawer.
pub(crate) struct RightDrawerProps<'a> {
    /// Currently visible right-drawer tab (`Tickets` or `Artifact`).
    pub(crate) active_tab: RightDrawerTab,
    /// Clamped logical drawer width sized for `active_tab`.
    pub(crate) width_px: f32,
    /// Tickets panel caches, filter, and dispatch launcher state.
    pub(crate) tickets: &'a TicketsPanelState,
    /// Native `WKWebView` Artifact host state.
    pub(crate) artifact_host: &'a ArtifactPanelHost,
    /// Inline URL / local path input state for the Artifacts tab.
    pub(crate) artifact_input: &'a ArtifactInputState,
}

/// Renders the unified collapsible right-hand drawer with a segmented `Tickets | Artifacts` header switcher.
pub(crate) fn render_right_drawer(
    controller: &CockpitController,
    props: RightDrawerProps<'_>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let tickets_count = props.tickets.cached_grouped.total_count();
    let has_active_artifact = props.artifact_host.active_artifact().is_some();
    let tickets_active = props.active_tab == RightDrawerTab::Tickets;
    let artifacts_active = props.active_tab == RightDrawerTab::Artifact;

    let body = match props.active_tab {
        RightDrawerTab::Tickets => {
            render_tickets_tab_content(controller, props.tickets, colors, cx).into_any_element()
        }
        RightDrawerTab::Artifact => {
            render_artifact_tab_content(props.artifact_host, props.artifact_input, colors, cx)
                .into_any_element()
        }
    };

    div()
        .id("unified-right-drawer")
        .flex_shrink_0()
        .w(px(props.width_px))
        .h_full()
        .min_h_0()
        .flex()
        .flex_col()
        .bg(rgb(colors.bg_panel))
        .border_l_1()
        .border_color(rgb(colors.border_subtle))
        .child(
            div()
                .flex_shrink_0()
                .h(px(theme::PANEL_HEADER_HEIGHT_PX))
                .px_2p5()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .p_0p5()
                        .gap_0p5()
                        .rounded_md()
                        .bg(rgb(colors.bg_window))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .child(render_drawer_tab_button(
                            "right-drawer-tab-tickets",
                            RightDrawerTab::Tickets,
                            tickets_active,
                            Some(tickets_count),
                            false,
                            colors,
                            cx,
                        ))
                        .child(render_drawer_tab_button(
                            "right-drawer-tab-artifacts",
                            RightDrawerTab::Artifact,
                            artifacts_active,
                            None,
                            has_active_artifact,
                            colors,
                            cx,
                        )),
                )
                .child(
                    div()
                        .id("right-drawer-collapse-button")
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .rounded_md()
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
                                shell.toggle_right_drawer(window, cx);
                            }),
                        )
                        .child("⌘B"),
                ),
        )
        .child(body)
}

/// Renders one segment pill (`Tickets` or `Artifacts`) inside the unified right-drawer tab switcher.
fn render_drawer_tab_button(
    id: &'static str,
    tab: RightDrawerTab,
    selected: bool,
    count_badge: Option<usize>,
    show_live_dot: bool,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_sm()
        .cursor_pointer()
        .flex()
        .items_center()
        .gap_1p5()
        .bg(if selected {
            rgb(colors.bg_surface_active)
        } else {
            rgb(colors.bg_window)
        })
        .when(!selected, |el| {
            el.hover(|style| style.bg(rgb(colors.bg_surface_hover)))
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, window, cx| {
                cx.stop_propagation();
                shell.select_right_drawer_tab(tab, window, cx);
            }),
        )
        .when(show_live_dot, |el| {
            el.child(
                div()
                    .size(px(ARTIFACT_ACTIVE_DOT_PX))
                    .rounded_full()
                    .bg(rgb(colors.status_running)),
            )
        })
        .child(
            div()
                .text_xs()
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if selected {
                    rgb(colors.text_primary)
                } else {
                    rgb(colors.text_secondary)
                })
                .child(tab.label()),
        )
        .when_some(count_badge, |el, count| {
            el.child(
                div()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child(format!("{count}")),
            )
        })
}
