use code_buddy_core::{
    BuddyStateController, BuddyViewState, ClamshellBehavior, CockpitController, KeepAliveSummary,
    PanelSlot, ThemeColors,
};
use gpui::{Context, FontWeight, ImageSource, MouseButton, Window, div, prelude::*, px, rgb};

use crate::buddy_sprites::BuddySpriteAtlas;
use crate::cockpit_shell::CockpitShell;
use crate::theme;

/// Width in logical pixels of the Keep Alive popover (wide enough to display honest clamshell copy without cramped line wraps).
const KEEP_ALIVE_POPOVER_WIDTH_PX: f32 = 344.0;
/// Horizontal gap in logical pixels separating the Keep Alive popover from the Left Sidebar right border.
const KEEP_ALIVE_POPOVER_HORIZONTAL_GAP_PX: f32 = 8.0;
/// Bottom inset in logical pixels lifting the Keep Alive popover cleanly above the window bottom edge.
const KEEP_ALIVE_POPOVER_BOTTOM_OFFSET_PX: f32 = 12.0;
/// Font size in logical pixels for compact inline metadata badges (Lid-safe host and custom note).
pub(crate) const BUDDY_META_FONT_PX: f32 = 9.0;
/// Line height in logical pixels for compact inline metadata badges.
pub(crate) const BUDDY_META_LINE_HEIGHT_PX: f32 = 11.0;

/// Anchor coordinates for the Keep Alive clamshell popover floating beside the Left Sidebar footer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct KeepAlivePopoverAnchor {
    pub(crate) left_px: f32,
    pub(crate) bottom_px: f32,
    pub(crate) width_px: f32,
}

/// Computes the non-clipping window-relative anchor placing the Keep Alive popover beside the Sidebar footer.
pub(crate) const fn keep_alive_popover_anchor() -> KeepAlivePopoverAnchor {
    KeepAlivePopoverAnchor {
        left_px: theme::SIDEBAR_WIDTH_PX + KEEP_ALIVE_POPOVER_HORIZONTAL_GAP_PX,
        bottom_px: KEEP_ALIVE_POPOVER_BOTTOM_OFFSET_PX,
        width_px: KEEP_ALIVE_POPOVER_WIDTH_PX,
    }
}

/// Returns `true` only when inline Sidebar Buddy sprites are visible and have active Sessions to animate.
pub(crate) fn should_poll_inline_buddies(
    cockpit: &CockpitController,
    window_is_active: bool,
) -> bool {
    window_is_active
        && cockpit.is_panel_visible(PanelSlot::Sidebar)
        && cockpit.is_panel_visible(PanelSlot::BuddiesSliver)
        && !cockpit.sessions().is_empty()
}

/// UI state backing inline Sidebar Buddy sprites and animation frame polling.
pub(crate) struct BuddiesSliverState {
    pub(crate) controller: BuddyStateController,
    pub(crate) sprites: BuddySpriteAtlas,
    pub(crate) last_frame_signature: u64,
}

impl BuddiesSliverState {
    /// Initializes an empty lazy sprite atlas and Buddy animation state controller.
    pub(crate) fn new() -> Self {
        Self {
            controller: BuddyStateController::new(),
            sprites: BuddySpriteAtlas::new(),
            last_frame_signature: 0,
        }
    }

    /// Computes the current visible Buddy signature and returns `true` if a GPUI repaint is needed.
    pub(crate) fn poll_frame_changed(&mut self, cockpit: &CockpitController, now_ms: u64) -> bool {
        let signature = self.controller.frame_signature(cockpit, now_ms);
        if signature != self.last_frame_signature {
            self.last_frame_signature = signature;
            true
        } else {
            false
        }
    }

    /// Polls Buddy animation frames only when the window, Sidebar, and inline Buddies are visible with active Sessions.
    pub(crate) fn poll_frame_changed_if_visible(
        &mut self,
        cockpit: &CockpitController,
        window_is_active: bool,
        now_ms: u64,
    ) -> bool {
        if !should_poll_inline_buddies(cockpit, window_is_active) {
            return false;
        }
        self.poll_frame_changed(cockpit, now_ms)
    }
}

/// Bundled Keep Alive state passed into the Left Sidebar footer controls.
pub(crate) struct KeepAlivePanelProps<'a> {
    pub(crate) summary: &'a KeepAliveSummary,
    pub(crate) popover_open: bool,
}

/// Resolves the GPUI Metal `ImageSource` for a Session's built-in or custom Buddy sprite, pre-warming pose frames once.
pub(crate) fn resolve_buddy_sprite_source(
    buddy: &BuddyViewState,
    sprite_atlas: &mut BuddySpriteAtlas,
    window: &mut Window,
    cx: &mut Context<CockpitShell>,
) -> Option<ImageSource> {
    let target_image = if let Some(custom_grid) = buddy.custom_sprite.as_ref() {
        match sprite_atlas.custom_image(custom_grid) {
            Ok(image) => image,
            Err(err) => {
                eprintln!(
                    "code-buddy failed to build custom buddy sprite for {}: {err}",
                    buddy.session_id
                );
                lookup_builtin_sprite(buddy, sprite_atlas)?
            }
        }
    } else {
        // Pre-warm all frames for this (species, pose) pair once so animation swaps never flicker.
        match sprite_atlas.take_pose_frames_to_warm(buddy.species, buddy.pose) {
            Ok(Some(frames_to_warm)) => {
                for frame_image in frames_to_warm {
                    let _ = frame_image.use_render_image(window, cx);
                }
            }
            Ok(None) => {}
            Err(err) => {
                eprintln!(
                    "code-buddy failed to decode built-in buddy sprite for {}: {err}",
                    buddy.session_id
                );
                return None;
            }
        }
        lookup_builtin_sprite(buddy, sprite_atlas)?
    };

    Some(match target_image.clone().use_render_image(window, cx) {
        Some(render_image) => ImageSource::Render(render_image),
        None => ImageSource::Image(target_image),
    })
}

fn lookup_builtin_sprite(
    buddy: &BuddyViewState,
    sprite_atlas: &mut BuddySpriteAtlas,
) -> Option<std::sync::Arc<gpui::Image>> {
    match sprite_atlas.builtin_image(buddy.species, buddy.pose, buddy.frame_index) {
        Ok(image) => Some(image),
        Err(err) => {
            eprintln!(
                "code-buddy failed to decode built-in buddy sprite for {}: {err}",
                buddy.session_id
            );
            None
        }
    }
}

/// Renders the compact Left Sidebar footer toolbar holding the Keep Alive toggle + `ⓘ` trigger and Tickets toggle.
pub(crate) fn render_sidebar_footer_controls(
    controller: &CockpitController,
    keep_alive_props: KeepAlivePanelProps<'_>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let keep_alive = keep_alive_props.summary;
    let popover_open = keep_alive_props.popover_open;
    let tickets_visible = controller.is_panel_visible(PanelSlot::Tickets);
    let keep_alive_accent = clamshell_accent_color(keep_alive.clamshell_behavior, colors);

    div()
        .flex_shrink_0()
        .px_2p5()
        .py_2()
        .border_t_1()
        .border_color(rgb(colors.border_subtle))
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .rounded_md()
                .border_1()
                .border_color(if keep_alive.enabled {
                    rgb(keep_alive_accent)
                } else {
                    rgb(colors.border_subtle)
                })
                .bg(if keep_alive.enabled {
                    rgb(colors.bg_surface_active)
                } else {
                    rgb(colors.bg_surface)
                })
                .overflow_hidden()
                .child(
                    div()
                        .id("toggle-keep-alive")
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .px_2()
                        .py_1()
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.toggle_keep_alive(cx);
                            }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .size(px(theme::KEEP_ALIVE_STATUS_DOT_PX))
                                .rounded_full()
                                .bg(rgb(keep_alive_accent)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if keep_alive.enabled {
                                    rgb(colors.text_primary)
                                } else {
                                    rgb(colors.text_secondary)
                                })
                                .child(keep_alive.button_label.clone()),
                        ),
                )
                .child(
                    div()
                        .id("toggle-keep-alive-popover")
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .cursor_pointer()
                        .border_l_1()
                        .border_color(rgb(colors.border_subtle))
                        .bg(if popover_open {
                            rgb(colors.bg_surface_hover)
                        } else {
                            rgb(colors.bg_surface)
                        })
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.toggle_keep_alive_popover(cx);
                            }),
                        )
                        .child(if popover_open { "◂" } else { "ⓘ" }),
                ),
        )
        .child(
            div()
                .id("toggle-tickets-panel")
                .w_full()
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .bg(if tickets_visible {
                    rgb(colors.bg_surface_active)
                } else {
                    rgb(colors.bg_surface)
                })
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, _window, cx| {
                        shell.toggle_tickets_panel(cx);
                    }),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .child(if tickets_visible {
                            "Hide Tickets"
                        } else {
                            "Show Tickets"
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child("⌘B"),
                ),
        )
}

/// Renders the Keep Alive popover anchored beside the Left Sidebar footer displaying live AC/battery state,
/// honest macOS clamshell behavior, and remote Host Lid-safe persistence status.
pub(crate) fn render_keep_alive_popover(
    keep_alive: &KeepAliveSummary,
    keep_alive_probe_error: Option<&str>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let anchor = keep_alive_popover_anchor();
    let accent = clamshell_accent_color(keep_alive.clamshell_behavior, colors);
    let display_label = if keep_alive.external_display_connected {
        "Connected"
    } else {
        "None detected"
    };
    let assertion_label = if keep_alive.enabled {
        "PreventUserIdleSystemSleep (active)"
    } else {
        "Inactive (unprivileged IOKit)"
    };
    let remote_badge = if keep_alive.remote_lid_safe_hosts.is_empty() {
        "Lid-safe (remote)".to_string()
    } else {
        format!("Lid-safe ({})", keep_alive.remote_lid_safe_hosts.join(", "))
    };

    div()
        .id("keep-alive-popover")
        .occlude()
        .absolute()
        .bottom(px(anchor.bottom_px))
        .left(px(anchor.left_px))
        .w(px(anchor.width_px))
        .p_3()
        .rounded_lg()
        .bg(rgb(colors.bg_panel))
        .border_1()
        .border_color(rgb(colors.border_accent))
        .flex()
        .flex_col()
        .gap_2p5()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .child("Keep Alive Status"),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(colors.bg_surface))
                                .border_1()
                                .border_color(rgb(accent))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(accent))
                                .child(if keep_alive.enabled { "Active" } else { "Off" }),
                        ),
                )
                .child(
                    div()
                        .id("close-keep-alive-popover")
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface))
                                .text_color(rgb(colors.text_primary))
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.toggle_keep_alive_popover(cx);
                            }),
                        )
                        .child("×"),
                ),
        )
        .child(
            div()
                .p_2p5()
                .rounded_md()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(accent))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child(keep_alive.headline),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .child(keep_alive.lid_warning),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded_md()
                .bg(rgb(colors.bg_window))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .child(render_status_row(
                    "Power Source",
                    keep_alive.power_source.label(),
                    colors,
                ))
                .child(render_status_row("External Display", display_label, colors))
                .child(render_status_row(
                    "IOKit Assertion",
                    assertion_label,
                    colors,
                )),
        )
        .child(
            div()
                .p_2()
                .rounded_md()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(render_lid_safe_badge(remote_badge, false, colors))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text_primary))
                                .child("Remote Host Persistence"),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .child(keep_alive.remote_persistence_note.clone()),
                ),
        )
        .when_some(
            keep_alive_probe_error.map(str::to_string),
            |el, error_msg| {
                el.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(colors.bg_window))
                        .border_1()
                        .border_color(rgb(colors.status_error))
                        .text_xs()
                        .text_color(rgb(colors.status_error))
                        .child(error_msg),
                )
            },
        )
        .child(
            div().flex().items_center().justify_end().child(
                div()
                    .id("popover-toggle-keep-alive")
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if keep_alive.enabled {
                        rgb(colors.bg_surface_active)
                    } else {
                        rgb(colors.accent_primary)
                    })
                    .hover(|style| {
                        style.bg(if keep_alive.enabled {
                            rgb(colors.bg_surface_hover)
                        } else {
                            rgb(colors.accent_primary_hover)
                        })
                    })
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(colors.text_primary))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|shell, _, _window, cx| {
                            cx.stop_propagation();
                            shell.toggle_keep_alive(cx);
                        }),
                    )
                    .child(if keep_alive.enabled {
                        "Turn Off Keep Alive"
                    } else {
                        "Turn On Keep Alive"
                    }),
            ),
        )
}

/// Renders an explicit emerald `Lid-safe` badge used on remote Session rows and in the Keep Alive popover.
pub(crate) fn render_lid_safe_badge(
    label: String,
    compact: bool,
    colors: ThemeColors,
) -> impl IntoElement {
    let badge = div()
        .flex_shrink_0()
        .rounded_sm()
        .bg(rgb(colors.bg_panel))
        .border_1()
        .border_color(rgb(colors.status_running))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(colors.status_running))
        .child(label);

    if compact {
        badge
            .px_1()
            .whitespace_nowrap()
            .text_size(px(BUDDY_META_FONT_PX))
            .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
    } else {
        badge.px_1p5().py_0p5().text_xs()
    }
}

fn render_status_row(
    label: &'static str,
    value: &'static str,
    colors: ThemeColors,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child(label),
        )
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.text_primary))
                .child(value),
        )
}

const fn clamshell_accent_color(behavior: ClamshellBehavior, colors: ThemeColors) -> u32 {
    match behavior {
        ClamshellBehavior::IdleSleepAllowed => colors.status_stopped,
        ClamshellBehavior::AppleClamshellSupported => colors.status_running,
        ClamshellBehavior::IdleOnlyAcNoExternalDisplay
        | ClamshellBehavior::IdleOnlyOnBattery
        | ClamshellBehavior::IdleOnlyUnknownPower => colors.status_attention,
    }
}

#[cfg(test)]
mod tests {
    use code_buddy_core::{
        BuddyPose, BuddySpecies, CockpitController, Host, HostId, PanelSlot, SessionStatus,
    };

    use super::{BuddiesSliverState, keep_alive_popover_anchor, should_poll_inline_buddies};
    use crate::theme;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn build_controller_with_local_and_remote_hosts()
    -> Result<CockpitController, Box<dyn std::error::Error>> {
        let mut controller = CockpitController::new(Host::local(HostId::new("mbp"), "MacBook Pro"));
        controller.register_host(Host::remote_ssh(HostId::new("mini"), "Mac Mini", "mini"))?;
        Ok(controller)
    }

    #[test]
    fn inline_buddy_polling_pauses_when_sidebar_hidden_buddies_hidden_inactive_or_empty()
    -> TestResult {
        let mut controller = build_controller_with_local_and_remote_hosts()?;
        let mut buddies = BuddiesSliverState::new();

        // No sessions: polling stays paused even when window, Sidebar, and BuddiesSliver are visible.
        assert!(!should_poll_inline_buddies(&controller, true));
        assert!(!buddies.poll_frame_changed_if_visible(&controller, true, 0));
        assert!(!buddies.poll_frame_changed_if_visible(&controller, true, 125));

        let session_id = controller.create_session(&HostId::new("mbp"), "zsh".to_string(), None)?;
        assert!(should_poll_inline_buddies(&controller, true));
        assert!(buddies.poll_frame_changed_if_visible(&controller, true, 0));
        // Mid-frame tick at 60 ms should not trigger a repaint (8 FPS = 125 ms boundary).
        assert!(!buddies.poll_frame_changed_if_visible(&controller, true, 60));
        assert!(buddies.poll_frame_changed_if_visible(&controller, true, 125));

        // Hiding the Sidebar pauses inline Buddy polling cleanly.
        controller.set_panel_visible(PanelSlot::Sidebar, false)?;
        assert!(!should_poll_inline_buddies(&controller, true));
        assert!(!buddies.poll_frame_changed_if_visible(&controller, true, 250));
        assert!(!buddies.poll_frame_changed_if_visible(&controller, true, 375));

        // Restoring Sidebar and hiding BuddiesSliver pauses polling too.
        controller.set_panel_visible(PanelSlot::Sidebar, true)?;
        controller.set_panel_visible(PanelSlot::BuddiesSliver, false)?;
        assert!(!should_poll_inline_buddies(&controller, true));
        assert!(!buddies.poll_frame_changed_if_visible(&controller, true, 500));

        // Restoring both while window is inactive still pauses polling.
        controller.set_panel_visible(PanelSlot::BuddiesSliver, true)?;
        assert!(!should_poll_inline_buddies(&controller, false));
        assert!(!buddies.poll_frame_changed_if_visible(&controller, false, 625));

        // Active window + both visible + active session resumes polling.
        assert!(should_poll_inline_buddies(&controller, true));
        assert!(buddies.poll_frame_changed_if_visible(&controller, true, 750));

        // Custom static RGBA sprite triggers once on assignment, then stays silent across ticks.
        buddies
            .controller
            .set_custom_sprite(session_id, 4, 4, vec![255u8; 4 * 4 * 4])?;
        assert!(buddies.poll_frame_changed_if_visible(&controller, true, 750));
        assert!(!buddies.poll_frame_changed_if_visible(&controller, true, 875));
        assert!(!buddies.poll_frame_changed_if_visible(&controller, true, 1_000));

        // Updating note or species override triggers a repaint immediately.
        buddies
            .controller
            .set_note(session_id, Some("fixing #29".to_string()))?;
        assert!(buddies.poll_frame_changed_if_visible(&controller, true, 1_000));
        buddies
            .controller
            .set_species_override(session_id, BuddySpecies::LilCoach);
        assert!(buddies.poll_frame_changed_if_visible(&controller, true, 1_000));
        assert!(buddies.poll_frame_changed_if_visible(&controller, true, 1_125));

        // Closing the final session pauses polling again.
        controller.close_session(session_id)?;
        assert!(!should_poll_inline_buddies(&controller, true));
        assert!(!buddies.poll_frame_changed_if_visible(&controller, true, 1_250));
        Ok(())
    }

    #[test]
    fn keep_alive_popover_anchors_beside_sidebar_without_clipping() {
        let anchor = keep_alive_popover_anchor();
        assert!(anchor.left_px > theme::SIDEBAR_WIDTH_PX);
        assert!(anchor.bottom_px > 0.0);
        assert!(anchor.width_px >= 320.0);
        // Fits cleanly inside the default desktop window and compact 800 px windows.
        assert!(anchor.left_px + anchor.width_px <= theme::DEFAULT_WINDOW_WIDTH_PX);
        assert!(anchor.left_px + anchor.width_px <= 800.0);
    }

    #[test]
    fn inline_buddies_project_all_poses_metadata_and_valid_sprites() -> TestResult {
        let mut controller = build_controller_with_local_and_remote_hosts()?;
        let mut buddies = BuddiesSliverState::new();

        let running_id =
            controller.create_session(&HostId::new("mbp"), "local run".to_string(), None)?;
        let attention_id =
            controller.create_session(&HostId::new("mini"), "remote attn".to_string(), None)?;
        let stopped_id =
            controller.create_session(&HostId::new("mbp"), "stopped".to_string(), None)?;
        let error_id =
            controller.create_session(&HostId::new("mini"), "errored".to_string(), None)?;

        controller.set_session_status(running_id, SessionStatus::Running)?;
        controller.set_session_status(attention_id, SessionStatus::NeedsAttention)?;
        controller.set_session_status(stopped_id, SessionStatus::Stopped)?;
        controller.set_session_status(error_id, SessionStatus::Error)?;

        buddies
            .controller
            .set_species_override(attention_id, BuddySpecies::LilCoach);
        buddies
            .controller
            .set_note(attention_id, Some("review PR".to_string()))?;

        let views = buddies.controller.project_buddies(&controller, 250);
        assert_eq!(views.len(), 4);
        assert_eq!(views[0].pose, BuddyPose::Typing);
        assert_eq!(views[0].lid_safe_badge, None);
        assert_eq!(views[1].pose, BuddyPose::Waving);
        assert_eq!(views[1].species, BuddySpecies::LilCoach);
        assert_eq!(views[1].note.as_deref(), Some("review PR"));
        assert_eq!(views[1].lid_safe_badge.as_deref(), Some("Lid-safe (mini)"));
        assert_eq!(views[2].pose, BuddyPose::Snoozing);
        assert_eq!(views[3].pose, BuddyPose::Alarmed);
        assert_eq!(views[3].lid_safe_badge.as_deref(), Some("Lid-safe (mini)"));

        for view in &views {
            let image = buddies
                .sprites
                .builtin_image(view.species, view.pose, view.frame_index)?;
            assert_eq!(&image.bytes[0..8], b"\x89PNG\r\n\x1a\n");
        }
        Ok(())
    }
}
