use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use code_buddy_core::{
    AppSettings, BuddyIconId, BuddyPose, BuddyStateController, CockpitRuntime, CoreError,
    DEFAULT_TERMINAL_FONT_SIZE_PX, DefaultSidebarMode, IconPackId, KeyModifiers,
    MAX_TERMINAL_FONT_SIZE_PX, MIN_TERMINAL_FONT_SIZE_PX, PanelSlot, SessionBackend,
    TYPING_FRAME_DURATION_MS, TerminalBackend, ThemeColors, ThemePreset, frame_index_for_icon_at,
};
use gpui::{
    App, Bounds, Context, Entity, FocusHandle, FontWeight, KeyDownEvent, MouseButton, Render,
    SharedString, Subscription, Task, TitlebarOptions, WeakEntity, Window, WindowBounds,
    WindowHandle, WindowOptions, div, img, prelude::*, px, rgb, size,
};

use crate::buddy_sprites::BuddySpriteAtlas;
use crate::cockpit_shell::{CockpitShell, to_key_modifiers};
use crate::macos_window;
use crate::panels::{resolve_icon_sprite_source, simple_tooltip_builder};

/// Default width in logical pixels of the native macOS Settings window (520 px fits 8 preview sprites and 4 wrapping theme swatches per row cleanly).
pub const SETTINGS_WINDOW_WIDTH_PX: f32 = 520.0;
/// Default height in logical pixels of the native macOS Settings window (480 px fits all 3 preference sections comfortably with scroll headroom).
pub const SETTINGS_WINDOW_HEIGHT_PX: f32 = 480.0;
/// Maximum number of animated character sprites shown per Icon Pack preview strip (8 matches `BuddySpecies::DEFAULT_ROTATION` and `StandardBuddy::ALL` on a single 464 px card row).
pub const SETTINGS_PREVIEW_MAX_ICONS: usize = 8;
/// Logical width and height in pixels of each animated Buddy preview sprite (28 px keeps 8 sprites plus an overflow badge on one row with comfortable gaps).
pub const SETTINGS_PREVIEW_SPRITE_PX: f32 = 28.0;
/// Logical width in pixels of each wrapping Theme preset swatch card inside the 520 px Settings window (116 px fits 4 cards per row cleanly with 8 px gaps inside the 488 px inner body).
const SETTINGS_THEME_CARD_WIDTH_PX: f32 = 116.0;
/// Logical height in pixels of each Theme preset miniature preview swatch (28 px gives clear 16:9-like window proportions inside 116 px cards).
const SETTINGS_THEME_SWATCH_HEIGHT_PX: f32 = 28.0;
/// Logical width in pixels of the miniature sidebar bar inside each Theme preset preview swatch (14 px matches ~18% sidebar-to-window ratio).
const SETTINGS_THEME_SWATCH_SIDEBAR_PX: f32 = 14.0;
/// Diameter in logical pixels of the miniature status dots inside each Theme preset preview swatch (6 px keeps 3 dots legible inside a 28 px tall swatch).
const SETTINGS_THEME_SWATCH_DOT_PX: f32 = 6.0;
/// Diameter in logical pixels of each circular Needs-Attention color swatch button in Settings (18 px is easy to click while keeping all swatches on one compact row).
const SETTINGS_ATTENTION_SWATCH_PX: f32 = 18.0;

/// Curated Needs-Attention border highlight swatch offered inside the Settings window (`RULE-027`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttentionColorSwatch {
    /// Stable lowercase slug used for GPUI element IDs.
    pub slug: &'static str,
    /// Human-readable swatch name rendered in hover tooltips.
    pub label: &'static str,
    /// Explicit `0xRRGGBB` override, or `None` to inherit the active palette's default `status_attention`.
    pub color: Option<u32>,
}

/// Ordered Needs-Attention color swatch choices rendered in the Settings window's `THEME` section.
pub const ATTENTION_COLOR_SWATCHES: [AttentionColorSwatch; 8] = [
    AttentionColorSwatch {
        slug: "palette-default",
        label: "Palette Default",
        color: None,
    },
    AttentionColorSwatch {
        slug: "amber",
        label: "Amber",
        color: Some(0xFBBF24),
    },
    AttentionColorSwatch {
        slug: "cyan",
        label: "Cyan",
        color: Some(0x22D3EE),
    },
    AttentionColorSwatch {
        slug: "violet",
        label: "Violet",
        color: Some(0xA78BFA),
    },
    AttentionColorSwatch {
        slug: "emerald",
        label: "Emerald",
        color: Some(0x34D399),
    },
    AttentionColorSwatch {
        slug: "coral",
        label: "Coral",
        color: Some(0xFF7A59),
    },
    AttentionColorSwatch {
        slug: "crisp-white",
        label: "Crisp White",
        color: Some(0xF5F5F5),
    },
    AttentionColorSwatch {
        slug: "crisp-ink",
        label: "Crisp Ink",
        color: Some(0x18181B),
    },
];
/// Width in logical pixels of the pill toggle switch track (38 px matches standard macOS compact switch width).
const SETTINGS_TOGGLE_TRACK_WIDTH_PX: f32 = 38.0;
/// Height in logical pixels of the pill toggle switch track (20 px aligns vertically with single-line `text_sm` row titles).
const SETTINGS_TOGGLE_TRACK_HEIGHT_PX: f32 = 20.0;
/// Diameter in logical pixels of the circular knob inside the pill toggle switch (14 px leaves a 3 px inset inside the 20 px track).
const SETTINGS_TOGGLE_KNOB_PX: f32 = 14.0;
/// Width in logical pixels of the terminal font-size readout pill inside the Settings `INTERFACE` row (`46 px` holds `28 px` cleanly without layout jitter).
const SETTINGS_FONT_SIZE_READOUT_WIDTH_PX: f32 = 46.0;
/// Width and height in logical pixels of the compact `-` / `+` font-size stepper buttons.
const SETTINGS_STEPPER_BUTTON_SIZE_PX: f32 = 22.0;
/// Animation tick interval for live Settings character strip previews (matches 8 FPS `TYPING_FRAME_DURATION_MS`).
const SETTINGS_ANIMATION_INTERVAL: Duration = Duration::from_millis(TYPING_FRAME_DURATION_MS);

/// Outcome of handling a keystroke while the native macOS Settings window has focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsWindowKeyAction {
    /// Close the Settings window without quitting Code Buddy (`Esc` or `Cmd+W`).
    Close,
    /// Leave the keystroke unhandled so global shortcuts or normal focus continue.
    Ignore,
}

/// Resolves whether a keystroke in the focused Settings window should close it (`Esc` or `Cmd+W`).
pub fn resolve_settings_window_key(key: &str, modifiers: KeyModifiers) -> SettingsWindowKeyAction {
    let is_plain_escape = !modifiers.platform
        && !modifiers.control
        && !modifiers.alt
        && !modifiers.shift
        && key == "escape";
    let is_cmd_w = modifiers.platform
        && !modifiers.control
        && !modifiers.alt
        && !modifiers.shift
        && key.eq_ignore_ascii_case("w");
    if is_plain_escape || is_cmd_w {
        SettingsWindowKeyAction::Close
    } else {
        SettingsWindowKeyAction::Ignore
    }
}

/// Dynamic slice of preview icons and overflow count projected from any registered `IconPackId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackPreviewStrip {
    /// Up to `SETTINGS_PREVIEW_MAX_ICONS` representative icons animated in the pack card.
    pub icons: &'static [BuddyIconId],
    /// Count of additional icons in the pack beyond `SETTINGS_PREVIEW_MAX_ICONS`.
    pub overflow_count: usize,
}

/// Projects the animated preview strip for any `IconPackId` without allocating (`RULE-027`).
pub fn pack_preview_strip(pack: IconPackId) -> PackPreviewStrip {
    let all = pack.icons();
    let visible_len = all.len().min(SETTINGS_PREVIEW_MAX_ICONS);
    PackPreviewStrip {
        icons: &all[..visible_len],
        overflow_count: all.len() - visible_len,
    }
}

/// Live snapshot of cockpit settings read by `SettingsWindow` on every render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsSnapshot {
    /// Active workspace-wide Buddy Icon Pack.
    pub icon_pack: IconPackId,
    /// Active cockpit Theme Preset.
    pub theme_preset: ThemePreset,
    /// Optional user-selected Needs-Attention highlight override (`None` = active palette default).
    pub attention_color: Option<u32>,
    /// Resolved live RGB palette applied to both cockpit and Settings windows.
    pub theme_colors: ThemeColors,
    /// Whether inline Sidebar Buddy sprites are currently visible.
    pub show_inline_buddies: bool,
    /// Persisted preferred Left Sessions Sidebar mode (`Expanded` or `Condensed`).
    pub default_sidebar_mode: DefaultSidebarMode,
    /// Active terminal monospace font size in logical pixels (`9..=28`).
    pub terminal_font_size_px: u8,
    /// Count of live Sessions currently carrying an explicit Buddy sprite override.
    pub session_override_count: usize,
}

/// Applies loaded `AppSettings` to `runtime` and `buddies` on startup, returning the resolved `(ThemePreset, ThemeColors)`.
pub fn apply_startup_app_settings<S, T>(
    runtime: &mut CockpitRuntime<S, T>,
    buddies: &mut BuddyStateController,
    settings: &AppSettings,
) -> Result<(ThemePreset, ThemeColors), CoreError>
where
    S: SessionBackend,
    T: TerminalBackend,
{
    buddies.set_active_pack(settings.icon_pack);
    runtime.set_panel_visible(PanelSlot::BuddiesSliver, settings.show_inline_buddies)?;
    runtime.set_panel_visible(PanelSlot::Sidebar, true)?;
    Ok((
        settings.theme_preset,
        ThemeColors::resolve(settings.theme_preset, settings.attention_color),
    ))
}

/// Builds centered `520×480` native macOS `WindowOptions` for the single-instance Settings window.
pub(crate) fn settings_window_options(cx: &App) -> WindowOptions {
    let bounds = Bounds::centered(
        None,
        size(px(SETTINGS_WINDOW_WIDTH_PX), px(SETTINGS_WINDOW_HEIGHT_PX)),
        cx,
    );
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some(crate::SETTINGS_WINDOW_TITLE.into()),
            ..Default::default()
        }),
        focus: true,
        show: true,
        is_resizable: true,
        is_minimizable: false,
        window_min_size: Some(size(
            px(SETTINGS_WINDOW_WIDTH_PX),
            px(SETTINGS_WINDOW_HEIGHT_PX),
        )),
        ..Default::default()
    }
}

/// Opens the single-instance native macOS Settings window or brings the existing instance to the foreground.
///
/// Defers `cx.activate(true)` onto the next foreground turn so synchronous AppKit `windowDidBecomeKey:`
/// callbacks never re-enter GPUI while `AppCell` is mutably borrowed.
pub(crate) fn open_or_focus_settings_window(
    cockpit: &Entity<CockpitShell>,
    slot: &Rc<Cell<Option<WindowHandle<SettingsWindow>>>>,
    settings_window_id: &Rc<Cell<Option<u32>>>,
    cx: &mut App,
) {
    if let Some(handle) = slot.get() {
        let activated = handle.update(cx, |view, window, _cx| {
            if let Some(id) = macos_window::cg_window_id_from_window(window) {
                view.own_window_id = Some(id);
                view.settings_window_id.set(Some(id));
            }
            view.focus_handle.focus(window);
            window.activate_window();
            window.refresh();
        });
        if activated.is_ok() {
            cx.spawn(async move |cx| {
                let _ = cx.update(|cx| cx.activate(true));
            })
            .detach();
            return;
        }
        slot.set(None);
        settings_window_id.set(None);
    }

    let cockpit_entity = cockpit.clone();
    let shared_window_id = Rc::clone(settings_window_id);
    let options = settings_window_options(cx);
    match cx.open_window(options, move |window, cx| {
        cx.new(|cx| SettingsWindow::new(cockpit_entity, shared_window_id, window, cx))
    }) {
        Ok(handle) => {
            slot.set(Some(handle));
            cx.spawn(async move |cx| {
                let _ = cx.update(|cx| cx.activate(true));
            })
            .detach();
        }
        Err(err) => {
            settings_window_id.set(None);
            eprintln!("code-buddy failed to open Settings window: {err}");
        }
    }
}

/// Closes the Settings window if one is currently open (called when the main cockpit window closes or via `ctl ui settings close`).
pub(crate) fn close_settings_window_if_open(
    slot: &Rc<Cell<Option<WindowHandle<SettingsWindow>>>>,
    settings_window_id: &Rc<Cell<Option<u32>>>,
    cx: &mut App,
) {
    settings_window_id.set(None);
    if let Some(handle) = slot.take() {
        let _ = handle.update(cx, |_view, window, _cx| {
            window.remove_window();
        });
    }
}

/// Dedicated native macOS GPUI Settings window synchronized live with `CockpitShell`.
pub struct SettingsWindow {
    /// Weak handle to the main `CockpitShell` entity so Settings never prevents cockpit teardown.
    cockpit: WeakEntity<CockpitShell>,
    /// Shared cell publishing this Settings window's live macOS `CGWindowID` to `CockpitShell`.
    settings_window_id: Rc<Cell<Option<u32>>>,
    /// Last `CGWindowID` captured for this window instance so `Drop` only clears its own ID.
    own_window_id: Option<u32>,
    /// Focus handle keeping `Esc` and `Cmd+W` key handling active inside the Settings window.
    focus_handle: FocusHandle,
    /// Lazy built-in BGRA8 `RenderImage` cache backing live animated Icon Pack preview strips.
    sprites: BuddySpriteAtlas,
    /// Last rendered `SettingsSnapshot` used to skip unfocused repaints during streaming PTY updates.
    last_snapshot: SettingsSnapshot,
    /// Tracks window activation so the 8 FPS preview timer pauses at 0 Hz when unfocused.
    window_is_active: bool,
    /// Launch timestamp driving deterministic animation phase across all pack preview strips.
    started_at: Instant,
    /// Subscription repainting Settings only when cockpit preference state actually changes.
    _cockpit_subscription: Subscription,
    /// Subscription pausing/resuming the preview animation timer on window focus changes.
    _activation_subscription: Subscription,
    /// Lightweight 8 FPS animation task active only while the Settings window is focused.
    animation_task: Option<Task<()>>,
}

impl Drop for SettingsWindow {
    fn drop(&mut self) {
        if self.own_window_id.is_some() && self.settings_window_id.get() == self.own_window_id {
            self.settings_window_id.set(None);
        }
    }
}

impl SettingsWindow {
    /// Creates a new `SettingsWindow` bound live to `cockpit`, records its macOS `CGWindowID`, and focuses its root keyboard handler.
    pub fn new(
        cockpit: Entity<CockpitShell>,
        settings_window_id: Rc<Cell<Option<u32>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);
        let window_is_active = window.is_window_active();
        let own_window_id = macos_window::cg_window_id_from_window(window);
        settings_window_id.set(own_window_id);
        let initial_snapshot = cockpit.read(cx).settings_snapshot();

        let cockpit_subscription = cx.observe(&cockpit, |view, cockpit, cx| {
            let next_snapshot = cockpit.read(cx).settings_snapshot();
            if next_snapshot != view.last_snapshot {
                view.last_snapshot = next_snapshot;
                cx.notify();
            }
        });
        let activation_subscription = cx.observe_window_activation(window, |view, window, cx| {
            view.window_is_active = window.is_window_active();
            if view.window_is_active {
                view.focus_handle.focus(window);
            }
            view.sync_animation_task(cx);
            cx.notify();
        });

        let mut view = Self {
            cockpit: cockpit.downgrade(),
            settings_window_id,
            own_window_id,
            focus_handle,
            sprites: BuddySpriteAtlas::new(),
            last_snapshot: initial_snapshot,
            window_is_active,
            started_at: Instant::now(),
            _cockpit_subscription: cockpit_subscription,
            _activation_subscription: activation_subscription,
            animation_task: None,
        };
        view.sync_animation_task(cx);
        view
    }

    /// Starts or stops the 8 FPS preview animation timer based on window focus state.
    fn sync_animation_task(&mut self, cx: &mut Context<Self>) {
        if !self.window_is_active {
            self.animation_task = None;
            return;
        }
        if self.animation_task.is_some() {
            return;
        }
        self.animation_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(SETTINGS_ANIMATION_INTERVAL)
                    .await;
                let keep_running = this.update(cx, |view, cx| {
                    if !view.window_is_active {
                        view.animation_task = None;
                        return false;
                    }
                    cx.notify();
                    true
                });
                if !matches!(keep_running, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Returns monotonic milliseconds elapsed since Settings opened, saturating at `u64::MAX`.
    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Closes the Settings window cleanly on `Esc` or `Cmd+W` without quitting Code Buddy.
    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = to_key_modifiers(event.keystroke.modifiers);
        if resolve_settings_window_key(event.keystroke.key.as_str(), modifiers)
            == SettingsWindowKeyAction::Close
        {
            cx.stop_propagation();
            window.remove_window();
        }
    }

    /// Renders the dynamic Buddy Icon Pack selector cards (iterating `IconPackId::ALL`) and override reset button.
    fn render_icon_pack_section(
        &mut self,
        snapshot: SettingsSnapshot,
        now_ms: u64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let has_overrides = snapshot.session_override_count > 0;
        let reset_label = if has_overrides {
            format!(
                "Reset All Session Overrides ({})",
                snapshot.session_override_count
            )
        } else {
            "Reset All Session Overrides".to_string()
        };

        let mut cards = div().flex().flex_col().gap_2();
        for pack in IconPackId::ALL {
            let is_active = pack == snapshot.icon_pack;
            let strip = pack_preview_strip(pack);
            let total_icons = pack.icons().len();

            let mut sprite_row = div().flex().items_center().gap_1p5();
            for &icon in strip.icons {
                let frame_index = frame_index_for_icon_at(icon, BuddyPose::Typing, now_ms);
                let sprite_element = match resolve_icon_sprite_source(
                    icon,
                    BuddyPose::Typing,
                    frame_index,
                    &mut self.sprites,
                ) {
                    Some(source) => img(source)
                        .size(px(SETTINGS_PREVIEW_SPRITE_PX))
                        .into_any_element(),
                    None => div()
                        .size(px(SETTINGS_PREVIEW_SPRITE_PX))
                        .into_any_element(),
                };
                sprite_row = sprite_row.child(sprite_element);
            }
            if strip.overflow_count > 0 {
                sprite_row = sprite_row.child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(colors.bg_panel))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(format!("+{}", strip.overflow_count)),
                );
            }

            cards = cards.child(
                div()
                    .id(SharedString::from(format!(
                        "settings-icon-pack-{}",
                        pack.slug()
                    )))
                    .px_3()
                    .py_2p5()
                    .rounded_lg()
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
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.set_active_icon_pack(pack, cx);
                                });
                            }
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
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
                                            .child(pack.label()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(if is_active {
                                                rgb(colors.text_secondary)
                                            } else {
                                                rgb(colors.text_muted)
                                            })
                                            .child(format!("{total_icons} icons")),
                                    ),
                            )
                            .when(is_active, |el| {
                                el.child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(rgb(colors.bg_window))
                                        .border_1()
                                        .border_color(rgb(colors.border_accent))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(colors.text_primary))
                                        .child("Active"),
                                )
                            }),
                    )
                    .child(sprite_row),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(section_heading("BUDDY ICON PACK", colors))
                    .child(
                        div()
                            .id("settings-reset-all-overrides")
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .border_1()
                            .border_color(if has_overrides {
                                rgb(colors.border_accent)
                            } else {
                                rgb(colors.border_subtle)
                            })
                            .bg(rgb(colors.bg_surface))
                            .when(has_overrides, |el| {
                                el.cursor_pointer()
                                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|view, _, _window, cx| {
                                            cx.stop_propagation();
                                            if let Some(cockpit) = view.cockpit.upgrade() {
                                                cockpit.update(cx, |shell, cx| {
                                                    shell.reset_all_buddy_overrides(cx);
                                                });
                                            }
                                        }),
                                    )
                            })
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if has_overrides {
                                rgb(colors.text_primary)
                            } else {
                                rgb(colors.text_muted)
                            })
                            .child(reset_label),
                    ),
            )
            .child(cards)
    }

    /// Renders the wrapping Theme Preset swatch cards (`ThemePreset::ALL`) and Needs-Attention highlight color picker.
    fn render_theme_section(
        &self,
        snapshot: SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let palette_default_attention =
            ThemeColors::from_preset(snapshot.theme_preset).status_attention;
        let mut swatches = div().w_full().flex().flex_wrap().gap_2();

        for preset in ThemePreset::ALL {
            let is_active = preset == snapshot.theme_preset;
            let palette = ThemeColors::from_preset(preset);
            swatches = swatches.child(
                div()
                    .id(SharedString::from(format!(
                        "settings-theme-{}",
                        preset.as_str()
                    )))
                    .w(px(SETTINGS_THEME_CARD_WIDTH_PX))
                    .px_1p5()
                    .py_2()
                    .rounded_lg()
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
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1p5()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.set_theme_preset(preset, cx);
                                });
                            }
                        }),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(SETTINGS_THEME_SWATCH_HEIGHT_PX))
                            .rounded_sm()
                            .overflow_hidden()
                            .border_1()
                            .border_color(rgb(palette.border_subtle))
                            .bg(rgb(palette.terminal_bg))
                            .flex()
                            .flex_row()
                            .child(
                                div()
                                    .w(px(SETTINGS_THEME_SWATCH_SIDEBAR_PX))
                                    .h_full()
                                    .bg(rgb(palette.bg_panel))
                                    .border_r_1()
                                    .border_color(rgb(palette.border_subtle)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .h_full()
                                    .px_1()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap_1()
                                    .child(swatch_dot(palette.border_accent))
                                    .child(swatch_dot(palette.status_running))
                                    .child(swatch_dot(palette.status_attention)),
                            ),
                    )
                    .child(
                        div()
                            .max_w_full()
                            .truncate()
                            .text_xs()
                            .font_weight(if is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_active {
                                rgb(colors.text_primary)
                            } else {
                                rgb(colors.text_secondary)
                            })
                            .child(preset.label()),
                    ),
            );
        }

        let mut attention_row = div().flex().flex_wrap().items_center().gap_1p5();
        for swatch in ATTENTION_COLOR_SWATCHES {
            let is_selected = snapshot.attention_color == swatch.color;
            let fill_color = swatch.color.unwrap_or(palette_default_attention);
            let tooltip_text = match swatch.color {
                Some(_) => swatch.label.to_string(),
                None => format!("{} ({})", swatch.label, snapshot.theme_preset.label()),
            };
            attention_row = attention_row.child(
                div()
                    .id(SharedString::from(format!(
                        "settings-attention-color-{}",
                        swatch.slug
                    )))
                    .p_0p5()
                    .rounded_full()
                    .cursor_pointer()
                    .border_2()
                    .border_color(if is_selected {
                        rgb(colors.border_accent)
                    } else {
                        rgb(colors.bg_surface)
                    })
                    .hover(|style| style.border_color(rgb(colors.text_secondary)))
                    .tooltip(simple_tooltip_builder(tooltip_text, colors))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.set_attention_color(swatch.color, cx);
                                });
                            }
                        }),
                    )
                    .child(
                        div()
                            .size(px(SETTINGS_ATTENTION_SWATCH_PX))
                            .rounded_full()
                            .bg(rgb(fill_color))
                            .border_1()
                            .border_color(rgb(colors.border_subtle))
                            .when(swatch.color.is_none(), |el| {
                                el.flex()
                                    .items_center()
                                    .justify_center()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(crate::theme::contrasting_foreground_for_bg(
                                        fill_color,
                                    )))
                                    .child("•")
                            }),
                    ),
            );
        }

        let attention_card = div()
            .px_3()
            .py_2p5()
            .rounded_lg()
            .bg(rgb(colors.bg_surface))
            .border_1()
            .border_color(rgb(colors.border_subtle))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.text_primary))
                                    .child("Attention Color"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(colors.text_muted))
                                    .child("Border cue when a Session waits for you"),
                            ),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(colors.bg_panel))
                            .border_2()
                            .border_color(rgb(colors.status_attention))
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(swatch_dot(colors.status_attention))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.text_primary))
                                    .child("Preview"),
                            ),
                    ),
            )
            .child(attention_row)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(swatch_dot(colors.status_error))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(colors.text_muted))
                            .child("Errors always highlight red"),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading("THEME", colors))
            .child(swatches)
            .child(attention_card)
    }

    /// Renders the Interface preferences section (inline Sidebar Buddies toggle and default Sidebar mode selector).
    fn render_interface_section(
        &self,
        snapshot: SettingsSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = snapshot.theme_colors;
        let inline_enabled = snapshot.show_inline_buddies;

        let mut sidebar_mode_buttons = div()
            .flex()
            .items_center()
            .p_0p5()
            .gap_0p5()
            .rounded_md()
            .bg(rgb(colors.bg_window))
            .border_1()
            .border_color(rgb(colors.border_subtle));
        for mode in DefaultSidebarMode::ALL {
            let is_selected = mode == snapshot.default_sidebar_mode;
            sidebar_mode_buttons = sidebar_mode_buttons.child(
                div()
                    .id(SharedString::from(format!(
                        "settings-sidebar-mode-{}",
                        mode.slug()
                    )))
                    .px_2p5()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(if is_selected {
                        rgb(colors.bg_surface_active)
                    } else {
                        rgb(colors.bg_window)
                    })
                    .when(!is_selected, |el| {
                        el.hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    })
                    .text_xs()
                    .font_weight(if is_selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if is_selected {
                        rgb(colors.text_primary)
                    } else {
                        rgb(colors.text_secondary)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _window, cx| {
                            cx.stop_propagation();
                            if let Some(cockpit) = view.cockpit.upgrade() {
                                cockpit.update(cx, |shell, cx| {
                                    shell.set_default_sidebar_mode(mode, cx);
                                });
                            }
                        }),
                    )
                    .child(mode.label()),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading("INTERFACE", colors))
            .child(
                div()
                    .rounded_lg()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .px_3()
                            .py_2p5()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text_primary))
                                            .child("Inline Sidebar Buddies"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(colors.text_muted))
                                            .child("Show animated characters beside Sessions"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("settings-toggle-inline-buddies")
                                    .w(px(SETTINGS_TOGGLE_TRACK_WIDTH_PX))
                                    .h(px(SETTINGS_TOGGLE_TRACK_HEIGHT_PX))
                                    .px_0p5()
                                    .rounded_full()
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(if inline_enabled {
                                        rgb(colors.border_accent)
                                    } else {
                                        rgb(colors.border_subtle)
                                    })
                                    .bg(if inline_enabled {
                                        rgb(colors.accent_primary)
                                    } else {
                                        rgb(colors.bg_window)
                                    })
                                    .flex()
                                    .items_center()
                                    .when(inline_enabled, |el| el.justify_end())
                                    .when(!inline_enabled, |el| el.justify_start())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|view, _, _window, cx| {
                                            cx.stop_propagation();
                                            if let Some(cockpit) = view.cockpit.upgrade() {
                                                cockpit.update(cx, |shell, cx| {
                                                    shell.toggle_show_inline_buddies(cx);
                                                });
                                            }
                                        }),
                                    )
                                    .child(
                                        div()
                                            .size(px(SETTINGS_TOGGLE_KNOB_PX))
                                            .rounded_full()
                                            .bg(rgb(colors.text_primary)),
                                    ),
                            ),
                    )
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(
                        div()
                            .px_3()
                            .py_2p5()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text_primary))
                                            .child("Default Sidebar Mode"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(colors.text_muted))
                                            .child("Left Sessions rail layout on launch"),
                                    ),
                            )
                            .child(sidebar_mode_buttons),
                    )
                    .child(div().h_px().w_full().bg(rgb(colors.border_subtle)))
                    .child(render_terminal_font_size_row(
                        snapshot.terminal_font_size_px,
                        colors,
                        cx,
                    )),
            )
    }
}

/// Renders the compact Terminal Font Size stepper (`-` / `{size} px` / `+` / `Reset`) inside Settings `INTERFACE`.
fn render_terminal_font_size_row(
    font_size_px: u8,
    colors: ThemeColors,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let can_decrease = font_size_px > MIN_TERMINAL_FONT_SIZE_PX;
    let can_increase = font_size_px < MAX_TERMINAL_FONT_SIZE_PX;
    let can_reset = font_size_px != DEFAULT_TERMINAL_FONT_SIZE_PX;

    let stepper = div()
        .flex()
        .items_center()
        .gap_1()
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
                .child(
                    div()
                        .id("settings-terminal-font-decrease")
                        .size(px(SETTINGS_STEPPER_BUTTON_SIZE_PX))
                        .rounded_sm()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if can_decrease {
                            rgb(colors.text_primary)
                        } else {
                            rgb(colors.text_muted)
                        })
                        .when(can_decrease, |el| {
                            el.cursor_pointer()
                                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                .tooltip(simple_tooltip_builder("Zoom Out Terminal (⌘−)", colors))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|view, _, _window, cx| {
                                        cx.stop_propagation();
                                        if let Some(cockpit) = view.cockpit.upgrade() {
                                            cockpit.update(cx, |shell, cx| {
                                                shell.zoom_out_terminal_font(None, cx);
                                            });
                                        }
                                    }),
                                )
                        })
                        .child("−"),
                )
                .child(
                    div()
                        .w(px(SETTINGS_FONT_SIZE_READOUT_WIDTH_PX))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child(format!("{font_size_px} px")),
                )
                .child(
                    div()
                        .id("settings-terminal-font-increase")
                        .size(px(SETTINGS_STEPPER_BUTTON_SIZE_PX))
                        .rounded_sm()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if can_increase {
                            rgb(colors.text_primary)
                        } else {
                            rgb(colors.text_muted)
                        })
                        .when(can_increase, |el| {
                            el.cursor_pointer()
                                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                .tooltip(simple_tooltip_builder("Zoom In Terminal (⌘+)", colors))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|view, _, _window, cx| {
                                        cx.stop_propagation();
                                        if let Some(cockpit) = view.cockpit.upgrade() {
                                            cockpit.update(cx, |shell, cx| {
                                                shell.zoom_in_terminal_font(None, cx);
                                            });
                                        }
                                    }),
                                )
                        })
                        .child("+"),
                ),
        )
        .child(
            div()
                .id("settings-terminal-font-reset")
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(if can_reset {
                    rgb(colors.border_accent)
                } else {
                    rgb(colors.border_subtle)
                })
                .bg(rgb(colors.bg_window))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if can_reset {
                    rgb(colors.text_primary)
                } else {
                    rgb(colors.text_muted)
                })
                .when(can_reset, |el| {
                    el.cursor_pointer()
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .tooltip(simple_tooltip_builder(
                            "Reset Terminal Font Size (⌘0)",
                            colors,
                        ))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|view, _, _window, cx| {
                                cx.stop_propagation();
                                if let Some(cockpit) = view.cockpit.upgrade() {
                                    cockpit.update(cx, |shell, cx| {
                                        shell.reset_terminal_font_size(None, cx);
                                    });
                                }
                            }),
                        )
                })
                .child("Reset"),
        );

    div()
        .px_3()
        .py_2p5()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .child("Terminal Font Size"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child("Scale terminal text with ⌘+, ⌘−, and ⌘0"),
                ),
        )
        .child(stepper)
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.own_window_id.is_none()
            && let Some(id) = macos_window::cg_window_id_from_window(window)
        {
            self.own_window_id = Some(id);
            self.settings_window_id.set(Some(id));
        }
        let Some(cockpit) = self.cockpit.upgrade() else {
            return div().size_full().into_any_element();
        };
        let snapshot = cockpit.read(cx).settings_snapshot();
        self.last_snapshot = snapshot;
        let colors = snapshot.theme_colors;
        let now_ms = self.elapsed_ms();

        div()
            .id("code-buddy-settings-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(colors.bg_window))
            .text_color(rgb(colors.text_primary))
            .child(
                div()
                    .id("code-buddy-settings-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(self.render_icon_pack_section(snapshot, now_ms, cx))
                    .child(self.render_theme_section(snapshot, cx))
                    .child(self.render_interface_section(snapshot, cx)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(rgb(colors.border_subtle))
                    .bg(rgb(colors.bg_panel))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child("Saved to settings.json automatically")
                    .child("Esc or ⌘W to close"),
            )
            .into_any_element()
    }
}

/// Renders a consistent uppercase muted section heading inside the Settings window (`RULE-027`).
fn section_heading(title: &'static str, colors: ThemeColors) -> impl IntoElement {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(colors.text_muted))
        .child(title)
}

/// Renders one miniature accent dot inside a Theme preset preview swatch (`RULE-027`).
fn swatch_dot(color_rgb: u32) -> impl IntoElement {
    div()
        .size(px(SETTINGS_THEME_SWATCH_DOT_PX))
        .rounded_full()
        .bg(rgb(color_rgb))
}
