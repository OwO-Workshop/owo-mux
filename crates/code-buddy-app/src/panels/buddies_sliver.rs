use code_buddy_core::{
    BuddyStateController, BuddyViewState, ClamshellBehavior, CockpitController, KeepAliveSummary,
    PanelSlot, RightDrawerTab, ThemeColors,
};
use gpui::{Context, FontWeight, ImageSource, MouseButton, Window, div, prelude::*, px, rgb};

use crate::buddy_sprites::BuddySpriteAtlas;
use crate::cockpit_shell::CockpitShell;
use crate::panels::AmbientFooterProps;
use crate::theme;

/// Width in logical pixels of the Keep Alive popover (wide enough to display honest clamshell copy without cramped line wraps).
const KEEP_ALIVE_POPOVER_WIDTH_PX: f32 = 344.0;
/// Horizontal gap in logical pixels separating the Keep Alive popover from the Left Sidebar right border (8 px matches panel gutter spacing).
const KEEP_ALIVE_POPOVER_HORIZONTAL_GAP_PX: f32 = 8.0;
/// Bottom inset in logical pixels lifting the Keep Alive popover cleanly above the window bottom edge (12 px matches standard `p_3` chrome padding).
const KEEP_ALIVE_POPOVER_BOTTOM_OFFSET_PX: f32 = 12.0;
/// Minimum horizontal inset in logical pixels keeping the Keep Alive popover clear of narrow window edges (8 px matches `p_2` chrome padding).
const KEEP_ALIVE_POPOVER_EDGE_MARGIN_PX: f32 = 8.0;
/// Maximum width in logical pixels of the `Lid-safe` host list badge inside the 344 px popover so `"Remote Host Persistence"` never overflows.
const KEEP_ALIVE_POPOVER_BADGE_MAX_WIDTH_PX: f32 = 160.0;
/// Font size in logical pixels for compact inline metadata badges (9 px fits Lid-safe and custom notes beneath 14 px session titles).
pub(super) const BUDDY_META_FONT_PX: f32 = 9.0;
/// Line height in logical pixels for compact inline metadata badges (11 px gives 2 px vertical breathing room for 9 px labels).
pub(super) const BUDDY_META_LINE_HEIGHT_PX: f32 = 11.0;

/// Anchor coordinates for the Keep Alive clamshell popover floating beside the Left Sidebar footer.
#[derive(Debug, Clone, Copy, PartialEq)]
struct KeepAlivePopoverAnchor {
    /// Horizontal offset from the window's left edge in logical pixels, clamped inside narrow viewports.
    left_px: f32,
    /// Vertical inset from the window's bottom edge in logical pixels.
    bottom_px: f32,
    /// Rendered popover width in logical pixels, shrunk inside margins when the viewport is narrower than 344 px.
    width_px: f32,
}

/// Computes the non-clipping window-relative anchor placing the Keep Alive popover beside the Sidebar footer,
/// shifting left and shrinking width cleanly when `viewport_width_px` is narrower than the preferred span.
fn keep_alive_popover_anchor(viewport_width_px: f32) -> KeepAlivePopoverAnchor {
    let preferred_left_px = theme::SIDEBAR_WIDTH_PX + KEEP_ALIVE_POPOVER_HORIZONTAL_GAP_PX;
    let available_width_px = (viewport_width_px - 2.0 * KEEP_ALIVE_POPOVER_EDGE_MARGIN_PX).max(0.0);
    let width_px = if available_width_px > 0.0 {
        KEEP_ALIVE_POPOVER_WIDTH_PX.min(available_width_px)
    } else {
        KEEP_ALIVE_POPOVER_WIDTH_PX
    };
    let left_px = if viewport_width_px > 0.0 {
        let max_left_px = (viewport_width_px - width_px - KEEP_ALIVE_POPOVER_EDGE_MARGIN_PX)
            .max(KEEP_ALIVE_POPOVER_EDGE_MARGIN_PX);
        preferred_left_px.min(max_left_px)
    } else {
        preferred_left_px
    };
    KeepAlivePopoverAnchor {
        left_px,
        bottom_px: KEEP_ALIVE_POPOVER_BOTTOM_OFFSET_PX,
        width_px,
    }
}

/// Returns `true` only when inline Sidebar Buddy sprites are visible and have active Sessions to animate.
fn should_poll_inline_buddies(cockpit: &CockpitController, window_is_active: bool) -> bool {
    window_is_active
        && cockpit.is_panel_visible(PanelSlot::Sidebar)
        && cockpit.is_panel_visible(PanelSlot::BuddiesSliver)
        && !cockpit.sessions().is_empty()
}

/// UI state backing inline Sidebar Buddy sprites and animation frame polling.
pub(crate) struct BuddiesSliverState {
    /// Domain controller holding per-Session Buddy species, notes, custom sprites, and animation phase.
    pub(crate) controller: BuddyStateController,
    /// Lazy PNG sprite atlas caching decoded built-in frames and FIFO-evicted custom RGBA images.
    pub(crate) sprites: BuddySpriteAtlas,
    /// Hash of the last rendered Buddy frame state, stored so idle ticks skip redundant GPUI repaints.
    last_frame_signature: u64,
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
        let signature = self.controller.frame_signature(cockpit, now_ms);
        if signature != self.last_frame_signature {
            self.last_frame_signature = signature;
            true
        } else {
            false
        }
    }

    /// Returns the exact next Buddy animation frame boundary when visible and active, or `None` when idle/occluded.
    pub(crate) fn next_frame_deadline_ms(
        &self,
        cockpit: &CockpitController,
        window_is_active: bool,
        now_ms: u64,
    ) -> Option<u64> {
        if !should_poll_inline_buddies(cockpit, window_is_active) {
            return None;
        }
        self.controller.next_frame_deadline_ms(cockpit, now_ms)
    }
}

/// Bundled Keep Alive state passed into the Left Sidebar footer controls.
pub(crate) struct KeepAlivePanelProps<'a> {
    /// Current AC/battery, display, assertion, and remote Lid-safe summary derived from `KeepAliveController`.
    pub(crate) summary: &'a KeepAliveSummary,
    /// Whether the Keep Alive clamshell popover is currently visible beside the Sidebar footer.
    pub(crate) popover_open: bool,
}

/// Resolves the GPUI Metal `ImageSource` for a Session's built-in or custom Buddy sprite, pre-warming pose frames once.
pub(super) fn resolve_buddy_sprite_source(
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

/// Looks up a built-in Fitness Frenzy sprite frame, logging decode failures to stderr and returning `None`.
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

/// Formats the contextual Left Sidebar footer label reflecting the right drawer's open or last-active tab.
pub(crate) const fn right_drawer_footer_label(
    active: Option<RightDrawerTab>,
    last: RightDrawerTab,
) -> &'static str {
    match active {
        Some(RightDrawerTab::Tickets) => "Hide Panel (Tickets)",
        Some(RightDrawerTab::Artifact) => "Hide Panel (Artifacts)",
        None => match last {
            RightDrawerTab::Tickets => "Show Panel (Tickets)",
            RightDrawerTab::Artifact => "Show Panel (Artifacts)",
        },
    }
}

/// Renders the compact Left Sidebar footer toolbar holding the Keep Alive toggle + `ⓘ` trigger, ambient sliver toggle, and right-drawer toggle.
pub(super) fn render_sidebar_footer_controls(
    controller: &CockpitController,
    keep_alive_props: KeepAlivePanelProps<'_>,
    ambient_props: AmbientFooterProps,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let keep_alive = keep_alive_props.summary;
    let popover_open = keep_alive_props.popover_open;
    let active_right_tab = controller.active_right_drawer_tab();
    let last_right_tab = controller.last_right_drawer_tab();
    let drawer_open = active_right_tab.is_some();
    let drawer_button_label = right_drawer_footer_label(active_right_tab, last_right_tab);
    let keep_alive_accent = clamshell_accent_color(keep_alive.clamshell_behavior, colors);
    let ambient_label = if ambient_props.visible {
        format!("Ambient · {}", ambient_props.preset.label())
    } else {
        "Ambient Sliver".to_string()
    };
    let ambient_dot_color = if ambient_props.visible {
        colors.status_running
    } else {
        colors.status_stopped
    };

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
                .id("toggle-ambient-sliver")
                .w_full()
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap_1p5()
                .bg(if ambient_props.visible {
                    rgb(colors.bg_surface_active)
                } else {
                    rgb(colors.bg_surface)
                })
                .border_1()
                .border_color(if ambient_props.visible {
                    rgb(colors.border_accent)
                } else {
                    rgb(colors.border_subtle)
                })
                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.toggle_ambient_sliver(window, cx);
                    }),
                )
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
                                .size(px(theme::KEEP_ALIVE_STATUS_DOT_PX))
                                .rounded_full()
                                .bg(rgb(ambient_dot_color)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if ambient_props.visible {
                                    rgb(colors.text_primary)
                                } else {
                                    rgb(colors.text_secondary)
                                })
                                .child(ambient_label),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child("⌘⇧V"),
                ),
        )
        .child(
            div()
                .id("toggle-right-drawer")
                .w_full()
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .bg(if drawer_open {
                    rgb(colors.bg_surface_active)
                } else {
                    rgb(colors.bg_surface)
                })
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.toggle_right_drawer(window, cx);
                    }),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .child(drawer_button_label),
                ),
        )
}

/// Renders the Keep Alive popover anchored beside the Left Sidebar footer displaying live AC/battery state,
/// honest macOS clamshell behavior, and remote Host Lid-safe persistence status.
pub(crate) fn render_keep_alive_popover(
    keep_alive: &KeepAliveSummary,
    keep_alive_probe_error: Option<&str>,
    viewport_width_px: f32,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let anchor = keep_alive_popover_anchor(viewport_width_px);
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
                        .min_w_0()
                        .child(render_lid_safe_badge(remote_badge, false, colors))
                        .child(
                            div()
                                .flex_shrink_0()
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
pub(super) fn render_lid_safe_badge(
    label: String,
    compact: bool,
    colors: ThemeColors,
) -> impl IntoElement {
    let badge = div()
        .min_w_0()
        .whitespace_nowrap()
        .truncate()
        .rounded_sm()
        .bg(rgb(colors.bg_panel))
        .border_1()
        .border_color(rgb(colors.status_running))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(colors.status_running))
        .child(label);

    if compact {
        badge
            .max_w_full()
            .px_1()
            .text_size(px(BUDDY_META_FONT_PX))
            .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
    } else {
        badge
            .max_w(px(KEEP_ALIVE_POPOVER_BADGE_MAX_WIDTH_PX))
            .px_1p5()
            .py_0p5()
            .text_xs()
    }
}

/// Renders a two-column label/value telemetry row inside the Keep Alive popover.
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

/// Maps `ClamshellBehavior` to its status accent color (muted when off, green when lid-safe, amber when idle-only).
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
        BuddyPose, BuddySpecies, CockpitController, Host, HostId, PanelSlot, RightDrawerTab,
        SessionStatus, TYPING_FRAME_DURATION_MS,
    };

    use super::{
        BuddiesSliverState, KEEP_ALIVE_POPOVER_EDGE_MARGIN_PX,
        KEEP_ALIVE_POPOVER_HORIZONTAL_GAP_PX, KEEP_ALIVE_POPOVER_WIDTH_PX,
        keep_alive_popover_anchor, right_drawer_footer_label, should_poll_inline_buddies,
    };
    use crate::theme;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// Compact desktop window width in logical pixels (must fit the full un-clamped popover beside the Sidebar).
    const COMPACT_WINDOW_WIDTH_PX: f32 = 800.0;
    /// Narrow tiled window width in logical pixels where the popover must shift left without shrinking.
    const NARROW_WINDOW_WIDTH_PX: f32 = 520.0;
    /// Very narrow window width in logical pixels where the popover must both shift left and shrink width.
    const TINY_WINDOW_WIDTH_PX: f32 = 320.0;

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

        assert!(!should_poll_inline_buddies(&controller, true));
        assert!(!buddies.poll_frame_changed_if_visible(&controller, true, 0));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS
        ));

        let session_id = controller.create_session(&HostId::new("mbp"), "zsh".to_string(), None)?;
        assert!(should_poll_inline_buddies(&controller, true));
        assert!(buddies.poll_frame_changed_if_visible(&controller, true, 0));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS - 1
        ));
        assert!(buddies.poll_frame_changed_if_visible(&controller, true, TYPING_FRAME_DURATION_MS));

        controller.set_panel_visible(PanelSlot::Sidebar, false)?;
        assert!(!should_poll_inline_buddies(&controller, true));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 2
        ));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 3
        ));

        controller.set_panel_visible(PanelSlot::Sidebar, true)?;
        controller.set_panel_visible(PanelSlot::BuddiesSliver, false)?;
        assert!(!should_poll_inline_buddies(&controller, true));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 4
        ));

        controller.set_panel_visible(PanelSlot::BuddiesSliver, true)?;
        assert!(!should_poll_inline_buddies(&controller, false));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            false,
            TYPING_FRAME_DURATION_MS * 5
        ));

        assert!(should_poll_inline_buddies(&controller, true));
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 6
        ));

        buddies
            .controller
            .set_custom_sprite(session_id, 4, 4, vec![255u8; 4 * 4 * 4])?;
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 6
        ));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 7
        ));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 8
        ));

        buddies
            .controller
            .set_note(session_id, Some("fixing #29".to_string()))?;
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 8
        ));
        buddies
            .controller
            .set_species_override(session_id, BuddySpecies::LilCoach);
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 8
        ));
        assert!(buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 9
        ));

        controller.close_session(session_id)?;
        assert!(!should_poll_inline_buddies(&controller, true));
        assert!(!buddies.poll_frame_changed_if_visible(
            &controller,
            true,
            TYPING_FRAME_DURATION_MS * 10
        ));
        Ok(())
    }

    #[test]
    fn keep_alive_popover_anchors_beside_sidebar_and_clamps_on_narrow_windows() {
        let preferred_left = theme::SIDEBAR_WIDTH_PX + KEEP_ALIVE_POPOVER_HORIZONTAL_GAP_PX;
        let clamp_boundary =
            preferred_left + KEEP_ALIVE_POPOVER_WIDTH_PX + KEEP_ALIVE_POPOVER_EDGE_MARGIN_PX;

        let default_anchor = keep_alive_popover_anchor(theme::DEFAULT_WINDOW_WIDTH_PX);
        assert_eq!(default_anchor.left_px, preferred_left);
        assert_eq!(default_anchor.width_px, KEEP_ALIVE_POPOVER_WIDTH_PX);
        assert!(default_anchor.bottom_px > 0.0);
        assert!(
            default_anchor.left_px + default_anchor.width_px + KEEP_ALIVE_POPOVER_EDGE_MARGIN_PX
                <= theme::DEFAULT_WINDOW_WIDTH_PX
        );

        let compact_anchor = keep_alive_popover_anchor(COMPACT_WINDOW_WIDTH_PX);
        assert_eq!(compact_anchor.left_px, preferred_left);
        assert_eq!(compact_anchor.width_px, KEEP_ALIVE_POPOVER_WIDTH_PX);
        assert!(
            compact_anchor.left_px + compact_anchor.width_px + KEEP_ALIVE_POPOVER_EDGE_MARGIN_PX
                <= COMPACT_WINDOW_WIDTH_PX
        );

        let at_boundary = keep_alive_popover_anchor(clamp_boundary);
        assert_eq!(at_boundary.left_px, preferred_left);
        assert_eq!(at_boundary.width_px, KEEP_ALIVE_POPOVER_WIDTH_PX);

        let just_below = keep_alive_popover_anchor(clamp_boundary - 1.0);
        assert_eq!(just_below.left_px, preferred_left - 1.0);
        assert_eq!(just_below.width_px, KEEP_ALIVE_POPOVER_WIDTH_PX);

        let narrow_anchor = keep_alive_popover_anchor(NARROW_WINDOW_WIDTH_PX);
        assert!(narrow_anchor.left_px >= KEEP_ALIVE_POPOVER_EDGE_MARGIN_PX);
        assert!(narrow_anchor.left_px < preferred_left);
        assert_eq!(narrow_anchor.width_px, KEEP_ALIVE_POPOVER_WIDTH_PX);
        assert!(
            narrow_anchor.left_px + narrow_anchor.width_px + KEEP_ALIVE_POPOVER_EDGE_MARGIN_PX
                <= NARROW_WINDOW_WIDTH_PX
        );

        let tiny_anchor = keep_alive_popover_anchor(TINY_WINDOW_WIDTH_PX);
        assert_eq!(tiny_anchor.left_px, KEEP_ALIVE_POPOVER_EDGE_MARGIN_PX);
        assert_eq!(
            tiny_anchor.width_px,
            TINY_WINDOW_WIDTH_PX - 2.0 * KEEP_ALIVE_POPOVER_EDGE_MARGIN_PX
        );
        assert!(
            tiny_anchor.left_px + tiny_anchor.width_px + KEEP_ALIVE_POPOVER_EDGE_MARGIN_PX
                <= TINY_WINDOW_WIDTH_PX
        );

        let zero_anchor = keep_alive_popover_anchor(0.0);
        assert_eq!(zero_anchor.left_px, preferred_left);
        assert_eq!(zero_anchor.width_px, KEEP_ALIVE_POPOVER_WIDTH_PX);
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
            assert!(image.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        }
        Ok(())
    }

    #[test]
    fn right_drawer_footer_label_reflects_open_and_collapsed_last_tab() {
        assert_eq!(
            right_drawer_footer_label(Some(RightDrawerTab::Tickets), RightDrawerTab::Tickets),
            "Hide Panel (Tickets)"
        );
        assert_eq!(
            right_drawer_footer_label(Some(RightDrawerTab::Artifact), RightDrawerTab::Artifact),
            "Hide Panel (Artifacts)"
        );
        assert_eq!(
            right_drawer_footer_label(None, RightDrawerTab::Tickets),
            "Show Panel (Tickets)"
        );
        assert_eq!(
            right_drawer_footer_label(None, RightDrawerTab::Artifact),
            "Show Panel (Artifacts)"
        );
    }

    #[test]
    fn next_frame_deadline_returns_none_when_occluded_hidden_or_empty_and_exact_boundary_when_active()
    -> TestResult {
        let mut controller = build_controller_with_local_and_remote_hosts()?;
        let buddies = BuddiesSliverState::new();

        assert_eq!(buddies.next_frame_deadline_ms(&controller, true, 100), None);

        let running_id =
            controller.create_session(&HostId::new("mbp"), "active run".to_string(), None)?;
        controller.set_session_status(running_id, SessionStatus::Running)?;

        assert_eq!(
            buddies.next_frame_deadline_ms(&controller, false, 100),
            None
        );

        let visible_deadline = buddies.next_frame_deadline_ms(&controller, true, 100);
        assert_eq!(
            visible_deadline,
            buddies.controller.next_frame_deadline_ms(&controller, 100)
        );
        assert!(visible_deadline.is_some());

        controller.set_panel_visible(PanelSlot::Sidebar, false)?;
        assert_eq!(buddies.next_frame_deadline_ms(&controller, true, 100), None);

        controller.set_panel_visible(PanelSlot::Sidebar, true)?;
        controller.set_panel_visible(PanelSlot::BuddiesSliver, false)?;
        assert_eq!(buddies.next_frame_deadline_ms(&controller, true, 100), None);
        Ok(())
    }
}
