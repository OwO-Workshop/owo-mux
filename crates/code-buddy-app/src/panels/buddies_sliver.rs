use code_buddy_core::{
    BuddyStateController, BuddyViewState, ClamshellBehavior, CockpitController, KeepAliveSummary,
    PanelSlot, SessionStatus, ThemeColors,
};
use gpui::{
    Context, FontWeight, ImageSource, MouseButton, SharedString, Window, div, img, prelude::*, px,
    rgb,
};

use crate::buddy_sprites::{BUDDY_SPRITE_LOGICAL_PX, BuddySpriteAtlas};
use crate::cockpit_shell::CockpitShell;
use crate::panels::status_color;
use crate::theme;

/// Width in logical pixels of the top-right Keep Alive popover (wide enough to display honest clamshell copy without cramped line wraps).
const KEEP_ALIVE_POPOVER_WIDTH_PX: f32 = 344.0;
/// Vertical gap in logical pixels separating the Keep Alive popover from the Buddies sliver bottom border.
const KEEP_ALIVE_POPOVER_VERTICAL_GAP_PX: f32 = 6.0;
/// Vertical offset placing the Keep Alive popover cleanly below the Buddies sliver border.
const KEEP_ALIVE_POPOVER_TOP_OFFSET_PX: f32 =
    theme::BUDDIES_SLIVER_HEIGHT_PX + KEEP_ALIVE_POPOVER_VERTICAL_GAP_PX;
/// Horizontal inset aligning the Keep Alive popover with the top-right chrome padding.
const KEEP_ALIVE_POPOVER_RIGHT_OFFSET_PX: f32 = 12.0;
/// Height in logical pixels of the compact Ticket/project pill underneath each Buddy sprite.
const BUDDY_PILL_HEIGHT_PX: f32 = 14.0;
/// Font size in logical pixels for the compact Ticket/project pill underneath each Buddy sprite.
const BUDDY_PILL_FONT_PX: f32 = 10.0;
/// Line height in logical pixels for the compact Ticket/project pill text.
const BUDDY_PILL_LINE_HEIGHT_PX: f32 = 12.0;
/// Diameter in logical pixels of the live status dot inside the compact Ticket/project pill.
const BUDDY_PILL_DOT_PX: f32 = 5.0;
/// Vertical gap in logical pixels between the pixel-art Buddy sprite and its compact Ticket/project pill.
const BUDDY_CARD_VERTICAL_GAP_PX: f32 = 1.0;
/// Vertical padding in logical pixels inside each Buddy card so sprite + pill fit inside the 56 px sliver.
const BUDDY_CARD_PAD_Y_PX: f32 = 1.0;
/// Horizontal padding in logical pixels inside each Buddy card.
const BUDDY_CARD_PAD_X_PX: f32 = 6.0;
/// Minimum width in logical pixels of a Buddy card so short labels like `#9` stay easy to click.
const BUDDY_CARD_MIN_WIDTH_PX: f32 = 58.0;
/// Maximum width in logical pixels of inline Buddy note chips so long Ticket titles never stretch or wrap cards.
const BUDDY_META_MAX_WIDTH_PX: f32 = 108.0;
/// Font size in logical pixels for compact inline metadata badges (Lid-safe host and custom note).
const BUDDY_META_FONT_PX: f32 = 9.0;
/// Line height in logical pixels for compact inline metadata badges.
const BUDDY_META_LINE_HEIGHT_PX: f32 = 11.0;

/// UI state owned by the Top-Middle Buddies GPUI Metal sliver.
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
}

/// Bundled Keep Alive state passed into `render_buddies_sliver_panel`.
pub(crate) struct KeepAlivePanelProps<'a> {
    pub(crate) summary: &'a KeepAliveSummary,
    pub(crate) popover_open: bool,
}

/// Renders the Top-Middle Buddies GPUI Metal sliver, remote Lid-safe badges, Keep Alive toggle, and Tickets toggle.
pub(crate) fn render_buddies_sliver_panel(
    controller: &CockpitController,
    buddies_state: &mut BuddiesSliverState,
    now_ms: u64,
    keep_alive_props: KeepAlivePanelProps<'_>,
    colors: ThemeColors,
    window: &mut Window,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let keep_alive = keep_alive_props.summary;
    let popover_open = keep_alive_props.popover_open;
    let tickets_visible = controller.is_panel_visible(PanelSlot::Tickets);
    let keep_alive_accent = clamshell_accent_color(keep_alive.clamshell_behavior, colors);
    let buddies = buddies_state.controller.project_buddies(controller, now_ms);

    let mut buddy_strip = div()
        .id("buddies-strip-scroll")
        .flex()
        .items_center()
        .gap_2()
        .flex_1()
        .min_w_0()
        .overflow_x_scroll();

    for buddy in buddies {
        let sprite_source =
            resolve_buddy_sprite_source(&buddy, &mut buddies_state.sprites, window, cx);
        buddy_strip = buddy_strip.child(render_buddy_card(&buddy, sprite_source, colors, cx));
    }

    // Release any FIFO-evicted custom sprite handles from GPUI's global asset cache.
    for evicted in buddies_state.sprites.drain_evicted_custom_images() {
        evicted.remove_asset(cx);
    }

    if controller.sessions().is_empty() {
        buddy_strip = buddy_strip.child(
            div()
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child("Buddies Sliver — spawn a Session to meet your Buddy"),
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
        .bg(rgb(colors.bg_panel))
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .child(buddy_strip)
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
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
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .px_2p5()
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
                                        .size(px(theme::BUDDY_STATUS_DOT_PX))
                                        .rounded_full()
                                        .bg(rgb(keep_alive_accent)),
                                )
                                .child(
                                    div()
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
                                .child(if popover_open { "▴" } else { "ⓘ" }),
                        ),
                )
                .child(
                    div()
                        .id("toggle-tickets-panel")
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(if tickets_visible {
                            rgb(colors.bg_surface_active)
                        } else {
                            rgb(colors.bg_surface)
                        })
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .text_xs()
                        .text_color(rgb(colors.text_primary))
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

fn resolve_buddy_sprite_source(
    buddy: &BuddyViewState,
    sprite_atlas: &mut BuddySpriteAtlas,
    window: &mut Window,
    cx: &mut Context<CockpitShell>,
) -> Option<ImageSource> {
    let target_image = if let Some(custom_grid) = buddy.custom_sprite.as_ref() {
        match sprite_atlas.custom_image(custom_grid) {
            Ok(image) => Some(image),
            Err(err) => {
                eprintln!(
                    "code-buddy failed to build custom buddy sprite for {}: {err}",
                    buddy.session_id
                );
                match sprite_atlas.builtin_image(buddy.species, buddy.pose, buddy.frame_index) {
                    Ok(fallback) => Some(fallback),
                    Err(builtin_err) => {
                        eprintln!(
                            "code-buddy failed to decode built-in buddy sprite for {}: {builtin_err}",
                            buddy.session_id
                        );
                        None
                    }
                }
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
                    "code-buddy failed to warm buddy sprite frames for {}: {err}",
                    buddy.session_id
                );
            }
        }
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
    }?;

    Some(match target_image.clone().use_render_image(window, cx) {
        Some(render_image) => ImageSource::Render(render_image),
        None => ImageSource::Image(target_image),
    })
}

fn render_buddy_card(
    buddy: &BuddyViewState,
    sprite_source: Option<ImageSource>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let session_id = buddy.session_id;
    let border_hex = if buddy.is_active {
        colors.border_accent
    } else if buddy.unread_attention {
        colors.status_attention
    } else if buddy.status == SessionStatus::Error {
        colors.status_error
    } else {
        colors.border_subtle
    };
    let bg_hex = if buddy.is_active {
        colors.bg_surface_active
    } else {
        colors.bg_surface
    };

    let has_side_meta = buddy.lid_safe_badge.is_some() || buddy.note.is_some();

    let mut top_row = div().flex().items_center().justify_center().gap_1();
    top_row = match sprite_source {
        Some(source) => top_row.child(
            img(source)
                .flex_shrink_0()
                .size(px(BUDDY_SPRITE_LOGICAL_PX)),
        ),
        None => top_row.child(div().flex_shrink_0().size(px(BUDDY_SPRITE_LOGICAL_PX))),
    };

    if has_side_meta {
        let mut meta_col = div().flex().flex_col().items_start().gap_0p5();
        if let Some(badge_label) = buddy.lid_safe_badge.clone() {
            meta_col = meta_col.child(render_lid_safe_badge(badge_label, true, colors));
        }
        if let Some(note) = buddy.note.clone() {
            meta_col = meta_col.child(
                div()
                    .max_w(px(BUDDY_META_MAX_WIDTH_PX))
                    .whitespace_nowrap()
                    .truncate()
                    .px_1()
                    .rounded_sm()
                    .bg(rgb(colors.bg_window))
                    .text_size(px(BUDDY_META_FONT_PX))
                    .line_height(px(BUDDY_META_LINE_HEIGHT_PX))
                    .text_color(rgb(colors.text_secondary))
                    .child(note),
            );
        }
        top_row = top_row.child(meta_col);
    }

    div()
        .id(SharedString::from(format!(
            "buddy-pill-{}",
            session_id.raw()
        )))
        .flex_shrink_0()
        .min_w(px(BUDDY_CARD_MIN_WIDTH_PX))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(BUDDY_CARD_VERTICAL_GAP_PX))
        .px(px(BUDDY_CARD_PAD_X_PX))
        .py(px(BUDDY_CARD_PAD_Y_PX))
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(rgb(border_hex))
        .bg(rgb(bg_hex))
        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, window, cx| {
                shell.focus_session_by_id(session_id, window, cx);
            }),
        )
        .child(top_row)
        .child(
            div()
                .h(px(BUDDY_PILL_HEIGHT_PX))
                .px_1p5()
                .rounded_sm()
                .bg(rgb(colors.bg_window))
                .flex()
                .items_center()
                .justify_center()
                .gap_1()
                .child(
                    div()
                        .flex_shrink_0()
                        .size(px(BUDDY_PILL_DOT_PX))
                        .rounded_full()
                        .bg(rgb(status_color(buddy.status, colors))),
                )
                .child(
                    div()
                        .text_size(px(BUDDY_PILL_FONT_PX))
                        .line_height(px(BUDDY_PILL_LINE_HEIGHT_PX))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if buddy.is_active {
                            rgb(colors.text_primary)
                        } else {
                            rgb(colors.text_secondary)
                        })
                        .child(buddy.pill_label.clone()),
                ),
        )
}

/// Renders the anchored top-right Keep Alive popover displaying live AC/battery state,
/// honest macOS clamshell behavior, and remote Host Lid-safe persistence status.
pub(crate) fn render_keep_alive_popover(
    keep_alive: &KeepAliveSummary,
    keep_alive_probe_error: Option<&str>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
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
        .top(px(KEEP_ALIVE_POPOVER_TOP_OFFSET_PX))
        .right(px(KEEP_ALIVE_POPOVER_RIGHT_OFFSET_PX))
        .w(px(KEEP_ALIVE_POPOVER_WIDTH_PX))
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

fn render_lid_safe_badge(label: String, compact: bool, colors: ThemeColors) -> impl IntoElement {
    let badge = div()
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
