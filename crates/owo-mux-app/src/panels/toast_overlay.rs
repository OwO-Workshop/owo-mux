//! Non-intrusive bottom-right toast stack overlay and non-blocking macOS Bell player.

use gpui::{Context, FontWeight, MouseButton, SharedString, div, prelude::*, px, rgb};
use owo_mux_core::{
    BellPlayer, NotificationSettings, RepoSlug, ThemeColors, TicketId, TicketRecord, Toast,
    ToastKind, resolve_toast_accent_color,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::{render_close_icon, simple_tooltip_builder};

/// Logical width in pixels of each bottom-right toast card (`340 px` fits headlines and `"Configure"` cleanly without crowding the terminal).
pub const TOAST_CARD_WIDTH_PX: f32 = 340.0;
/// Diameter in logical pixels of the severity dot beside each toast card's heading.
const TOAST_DOT_SIZE_PX: f32 = 7.0;
/// Width and height in logical pixels of the top-right `×` dismiss button on each toast card.
const TOAST_DISMISS_BUTTON_SIZE_PX: f32 = 20.0;
/// Base inset in logical pixels from the bottom-right window corner (16 px matches Tailwind `bottom_4` / `right_4`).
const TOAST_EDGE_MARGIN_PX: f32 = 16.0;

/// Lightweight non-blocking macOS Bell player backed by AppKit `NSBeep()` (`PROG-038`).
///
/// Unit tests inject `owo_mux_core::SimBellPlayer` instead so tests never emit audio.
#[derive(Debug, Default)]
pub(crate) struct MacOsBellPlayer;

impl MacOsBellPlayer {
    /// Creates a new `MacOsBellPlayer`.
    pub(crate) const fn new() -> Self {
        Self
    }
}

#[cfg(target_os = "macos")]
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    fn NSBeep();
}

impl BellPlayer for MacOsBellPlayer {
    /// Plays the macOS user alert sound asynchronously via AppKit `NSBeep()`.
    ///
    /// Safety: `NSBeep` takes no arguments, returns `void`, and is part of the public AppKit C ABI already linked by GPUI on macOS.
    fn play_bell(&mut self, _kind: ToastKind) {
        #[cfg(target_os = "macos")]
        unsafe {
            NSBeep();
        }
    }
}

/// Identifies Tickets from `repo` that were open in `previous_records` and are absent from `fresh_open_tickets`.
pub(crate) fn detect_completed_tickets(
    previous_records: &[TicketRecord],
    repo: &RepoSlug,
    fresh_open_tickets: &[TicketRecord],
) -> Vec<(TicketId, u64, String)> {
    let mut completed = Vec::new();
    for old in previous_records {
        if !old.is_open || &old.repository != repo {
            continue;
        }
        let still_open = fresh_open_tickets
            .iter()
            .any(|fresh| fresh.number == old.number && fresh.repository == old.repository);
        if !still_open {
            completed.push((old.id.clone(), old.number, old.title.clone()));
        }
    }
    completed
}

/// Returns `true` when an error message originated from remote SSH/Host configuration or connectivity so the toast offers `"Configure"`.
pub(crate) fn error_should_offer_configure_hosts(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("host")
        || lower.contains("ssh")
        || lower.contains("remote")
        || lower.contains("config.toml")
        || lower.contains("tmux")
}

/// Computes the absolute bottom offset (in logical px) for the bottom-right toast stack (`RULE-024`).
///
/// Always adds `TOAST_EDGE_MARGIN_PX` above any finite positive `bottom_inset_px` so Row 3 footers
/// (`26 px`) get `42 px` (`>= 34 px`) of bottom clearance.
pub(crate) fn resolve_toast_stack_bottom_px(bottom_inset_px: f32) -> f32 {
    let safe_bottom_inset = if bottom_inset_px.is_finite() && bottom_inset_px > 0.0 {
        bottom_inset_px
    } else {
        0.0
    };
    TOAST_EDGE_MARGIN_PX + safe_bottom_inset
}

/// Computes the resting full-perimeter role-tinted 1 px border color for a rounded toast card (`RULE-024`).
pub(crate) fn resolve_toast_card_border_color(accent: u32, colors: ThemeColors) -> u32 {
    crate::theme::blend_rgb(colors.border_subtle, accent, 0.55)
}

/// Renders the bottom-right toast stack over the cockpit (elevated by `bottom_inset_px` above any visible bottom bar), returning `None` when empty so zero pointer events are intercepted.
pub(crate) fn render_toast_overlay(
    toasts: &[Toast],
    notifications: &NotificationSettings,
    bottom_inset_px: f32,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> Option<impl IntoElement + use<>> {
    if toasts.is_empty() {
        return None;
    }

    let mut stack = div()
        .id("toast-overlay-stack")
        .absolute()
        .bottom(px(resolve_toast_stack_bottom_px(bottom_inset_px)))
        .right_4()
        .w(px(TOAST_CARD_WIDTH_PX))
        .flex()
        .flex_col()
        .gap_2();

    for toast in toasts {
        let toast_id = toast.id;
        let accent = resolve_toast_accent_color(notifications, toast.kind, colors);
        let is_focusable_attention =
            toast.kind == ToastKind::NeedsAttention && toast.session_id.is_some();
        let action_button = toast.action.clone();
        let title_text = toast.title.clone();
        let body_text = toast.body.clone();
        let badge_label = toast.kind.label();

        let card_body = div()
            .flex_1()
            .min_w_0()
            .px_3()
            .py_2p5()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(TOAST_DOT_SIZE_PX))
                                    .rounded_full()
                                    .bg(rgb(accent)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(colors.text_primary))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(title_text),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "toast-dismiss-{}",
                                toast_id.as_u64()
                            )))
                            .flex_shrink_0()
                            .size(px(TOAST_DISMISS_BUTTON_SIZE_PX))
                            .rounded_sm()
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .text_color(rgb(colors.text_muted))
                            .hover(|style| {
                                style
                                    .bg(rgb(colors.bg_surface_hover))
                                    .text_color(rgb(colors.text_primary))
                            })
                            .tooltip(simple_tooltip_builder("Dismiss notification", colors))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |shell, _, _window, cx| {
                                    cx.stop_propagation();
                                    shell.dismiss_toast_by_id(toast_id, cx);
                                }),
                            )
                            .child(render_close_icon(colors.text_muted, 11.0)),
                    ),
            )
            .when_some(body_text, |el, body| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .child(body),
                )
            })
            .when(action_button.is_some() || is_focusable_attention, |el| {
                el.child(
                    div()
                        .pt_1()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(div().text_xs().text_color(rgb(colors.text_muted)).child(
                            if is_focusable_attention {
                                "Click to focus Session"
                            } else {
                                badge_label
                            },
                        ))
                        .when_some(action_button, |row, button| {
                            let label = button.label;
                            row.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "toast-action-{}",
                                        toast_id.as_u64()
                                    )))
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .bg(rgb(colors.bg_panel))
                                    .border_1()
                                    .border_color(rgb(accent))
                                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.text_primary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |shell, _, window, cx| {
                                            cx.stop_propagation();
                                            shell.handle_toast_action_click(toast_id, window, cx);
                                        }),
                                    )
                                    .child(label),
                            )
                        }),
                )
            });

        let border_color = resolve_toast_card_border_color(accent, colors);
        let card = div()
            .id(SharedString::from(format!(
                "toast-card-{}",
                toast_id.as_u64()
            )))
            .w_full()
            .overflow_hidden()
            .rounded_lg()
            .cursor_pointer()
            .bg(rgb(colors.bg_surface))
            .border_1()
            .border_color(rgb(border_color))
            .shadow_lg()
            .hover(|style| {
                style
                    .bg(rgb(colors.bg_surface_hover))
                    .border_color(rgb(accent))
            })
            .flex()
            .flex_row()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, _, window, cx| {
                    cx.stop_propagation();
                    shell.handle_toast_body_click(toast_id, window, cx);
                }),
            )
            .child(card_body);

        stack = stack.child(card);
    }

    Some(stack)
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{RepoSlug, ThemeColors, ThemePreset, TicketId, TicketRecord};

    use super::{
        TOAST_CARD_WIDTH_PX, detect_completed_tickets, error_should_offer_configure_hosts,
        resolve_toast_card_border_color, resolve_toast_stack_bottom_px,
    };

    #[test]
    fn toast_card_uses_role_tinted_border_without_rectangular_left_stripe() {
        let colors = ThemeColors::from_preset(ThemePreset::OwoBrass);
        let warn_border = resolve_toast_card_border_color(colors.context_warn, colors);
        let error_border = resolve_toast_card_border_color(colors.status_error, colors);
        assert_ne!(warn_border, colors.border_subtle);
        assert_ne!(error_border, colors.border_subtle);
        assert_ne!(warn_border, error_border);

        let source = include_str!("toast_overlay.rs");
        let prod = source
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .unwrap_or(source);
        assert!(
            !prod.contains("TOAST_ACCENT_STRIPE_PX"),
            "toast cards must not render a rectangular left accent stripe that clips rounded_lg() corners"
        );
        assert!(
            prod.contains("resolve_toast_card_border_color"),
            "toast cards must use a full-perimeter role-tinted 1px border"
        );
    }

    #[test]
    fn toast_stack_bottom_offset_clears_row3_footer_band() {
        let with_row3 = resolve_toast_stack_bottom_px(crate::panels::STATUS_BAR_HEIGHT_PX);
        assert!(
            with_row3 >= 34.0,
            "toast bottom offset ({with_row3}px) must sit >= 34px above window bottom to clear Row 3"
        );
        assert_eq!(with_row3, 42.0);
        assert_eq!(resolve_toast_stack_bottom_px(0.0), 16.0);
        assert_eq!(resolve_toast_stack_bottom_px(-10.0), 16.0);
        assert_eq!(resolve_toast_stack_bottom_px(f32::NAN), 16.0);
    }

    fn sample_ticket(repo: &RepoSlug, number: u64, title: &str) -> TicketRecord {
        TicketRecord {
            id: TicketId::new(format!("{repo}#{number}")),
            repository: repo.clone(),
            number,
            title: title.into(),
            url: format!("https://github.com/{repo}/issues/{number}"),
            body: String::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
            is_open: true,
            parent_number: None,
            sub_issue_total: 0,
            sub_issue_completed: 0,
            open_blocker_count: 0,
            blocked_by_numbers: Vec::new(),
            updated_at: None,
            author: None,
            comment_count: 0,
        }
    }

    #[test]
    fn detect_completed_tickets_reports_only_previously_open_tickets_in_target_repo()
    -> Result<(), Box<dyn std::error::Error>> {
        let repo_a = RepoSlug::parse("owner/alpha")?;
        let repo_b = RepoSlug::parse("owner/beta")?;
        let previous = vec![
            sample_ticket(&repo_a, 10, "Fix login"),
            sample_ticket(&repo_a, 11, "Add toast stack"),
            sample_ticket(&repo_b, 20, "Other repo issue"),
        ];
        let fresh = vec![sample_ticket(&repo_a, 10, "Fix login")];

        let completed = detect_completed_tickets(&previous, &repo_a, &fresh);
        assert_eq!(
            completed,
            vec![(
                TicketId::new("owner/alpha#11"),
                11,
                "Add toast stack".to_string()
            )]
        );
        Ok(())
    }

    #[test]
    fn host_error_classifier_matches_remote_and_ssh_failures_only() {
        assert!(error_should_offer_configure_hosts(
            "Host devbox is not configured in config.toml"
        ));
        assert!(error_should_offer_configure_hosts(
            "SSH control socket failed"
        ));
        assert!(!error_should_offer_configure_hosts(
            "Clipboard write failed"
        ));
        const {
            assert!(TOAST_CARD_WIDTH_PX == 340.0);
        }
    }
}
