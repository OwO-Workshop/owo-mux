use std::path::Path;

use gpui::{Context, FontWeight, MouseButton, div, prelude::*, px, rgb};
use owo_mux_core::{
    OwOAddonId, ThemeColors, detect_owo_speak_installed, is_macos_app_installed,
    is_owo_control_installed,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::simple_tooltip_builder;
use crate::theme;

/// Fixed logical width of the floating `+` Add-ons popover card (340 px fits product name, trust pill, and Install action cleanly).
const ADDONS_POPOVER_WIDTH_PX: f32 = 340.0;
/// Fixed logical width of the centered zero-network Local Install Sheet modal (520 px fits the `brew install` command on one line).
const ADDON_SHEET_WIDTH_PX: f32 = 520.0;

/// UI state tracking the dismissible `+` Add-ons popover, cached install probes, and zero-network local install sheet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AddonsPanelState {
    /// True while the quiet `+` Add-ons popover is open.
    pub(crate) popover_open: bool,
    /// When `Some`, displays the zero-network local install sheet for this add-on (when `OwO Control.app` is absent).
    pub(crate) local_install_sheet: Option<OwOAddonId>,
    /// Cached passive local install flags aligned with `OwOAddonId::ALL` (refreshed once on popover open, never per frame).
    pub(crate) installed_flags: [bool; 4],
    /// Cached passive check for `OwO Control.app` installation (refreshed once on popover open).
    pub(crate) owo_control_installed: bool,
}

impl AddonsPanelState {
    /// Refreshes cached passive local install status flags once when opening the `+` Add-ons popover.
    pub(crate) fn refresh_installed_statuses(
        &mut self,
        home_dir: Option<&Path>,
        current_exe: Option<&Path>,
        explicit_speak_socket: Option<&str>,
    ) {
        self.owo_control_installed = is_owo_control_installed(home_dir);
        for (idx, addon) in OwOAddonId::ALL.into_iter().enumerate() {
            self.installed_flags[idx] =
                is_addon_locally_installed(addon, home_dir, current_exe, explicit_speak_socket);
        }
    }

    /// Dismisses both the popover and local install sheet, returning `true` if either was open.
    pub(crate) fn dismiss_all(&mut self) -> bool {
        let was_open = self.popover_open || self.local_install_sheet.is_some();
        self.popover_open = false;
        self.local_install_sheet = None;
        was_open
    }

    /// Returns `true` when any add-ons overlay is currently visible (used for modal WebView occlusion).
    pub(crate) const fn has_overlay_open(&self) -> bool {
        self.popover_open || self.local_install_sheet.is_some()
    }
}

/// Passively checks whether an OwO Line sibling add-on is present locally (zero network).
pub(crate) fn is_addon_locally_installed(
    addon: OwOAddonId,
    home_dir: Option<&Path>,
    current_exe: Option<&Path>,
    explicit_speak_socket: Option<&str>,
) -> bool {
    if addon == OwOAddonId::Speak {
        return detect_owo_speak_installed(home_dir, current_exe, explicit_speak_socket);
    }
    match addon.macos_app_bundle_name() {
        Some(bundle_name) => is_macos_app_installed(bundle_name, home_dir),
        None => home_dir.is_some_and(|home| {
            let owo_home = owo_mux_core::resolve_owo_home_from_env(
                std::env::var("OWO_HOME").ok().as_deref(),
                home,
            );
            owo_home.join("harness").is_dir()
        }),
    }
}

/// Renders the dismissible `OwO Add-ons` popover anchored below the Right Drawer `+` button.
pub(crate) fn render_addons_popover_overlay(
    state: &AddonsPanelState,
    speak_transcripts_enabled: bool,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let mut rows = div().flex().flex_col().gap_2();
    let owo_control_installed = state.owo_control_installed;

    for (idx, addon) in OwOAddonId::ALL.into_iter().enumerate() {
        let installed = state.installed_flags[idx];
        let install_cta_label = if owo_control_installed {
            "Install in OwO Control"
        } else {
            "Install…"
        };
        let status_label = if installed {
            "Installed"
        } else {
            "Not installed"
        };
        let status_color = if installed {
            colors.status_running
        } else {
            colors.text_muted
        };

        let mut action_strip = div().flex().items_center().gap_1p5();

        if addon == OwOAddonId::Speak {
            let toggle_label = if speak_transcripts_enabled {
                "Disable Tab"
            } else {
                "Enable Tab"
            };
            let next_enabled = !speak_transcripts_enabled;
            action_strip = action_strip.child(
                div()
                    .id("addon-speak-toggle-tab")
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .bg(if speak_transcripts_enabled {
                        rgb(colors.bg_surface_active)
                    } else {
                        rgb(colors.bg_window)
                    })
                    .border_1()
                    .border_color(if speak_transcripts_enabled {
                        rgb(colors.accent_primary)
                    } else {
                        rgb(colors.border_subtle)
                    })
                    .text_color(rgb(colors.text_primary))
                    .hover(|style| {
                        style
                            .bg(rgb(colors.bg_surface_hover))
                            .border_color(rgb(colors.border_accent))
                    })
                    .tooltip(simple_tooltip_builder(
                        "Toggle OwO Speak Dictation tab (persists Always or Hidden; Auto available in Settings)",
                        colors,
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |shell, _, window, cx| {
                            cx.stop_propagation();
                            shell.set_speak_transcripts_tab(next_enabled, Some(window), cx);
                        }),
                    )
                    .child(toggle_label),
            );
        }

        if !installed {
            let install_id = match addon {
                OwOAddonId::Speak => "addon-install-speak",
                OwOAddonId::Control => "addon-install-control",
                OwOAddonId::Hardware => "addon-install-hardware",
                OwOAddonId::Harness => "addon-install-harness",
            };
            action_strip = action_strip.child(
                div()
                    .id(install_id)
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .bg(rgb(colors.bg_window))
                    .border_1()
                    .border_color(rgb(colors.accent_primary))
                    .text_color(rgb(colors.text_primary))
                    .hover(|style| {
                        style
                            .bg(rgb(colors.bg_surface_hover))
                            .border_color(rgb(colors.accent_primary_hover))
                    })
                    .tooltip(simple_tooltip_builder(
                        if owo_control_installed {
                            "Zero-network handoff to OwO Control.app"
                        } else {
                            "Show zero-network brew & air-gap install instructions"
                        },
                        colors,
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |shell, _, window, cx| {
                            cx.stop_propagation();
                            shell.handle_addon_install_click(addon, window, cx);
                        }),
                    )
                    .child(install_cta_label),
            );
        }

        rows = rows.child(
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
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(colors.text_primary))
                                        .child(addon.display_name()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(status_color))
                                        .child(status_label),
                                ),
                        )
                        .child(action_strip),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .child(addon.summary()),
                )
                .child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(colors.bg_window))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(addon.trust_badge()),
                ),
        );
    }

    div()
        .id("addons-popover-backdrop")
        .absolute()
        .inset_0()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, _, _window, cx| {
                cx.stop_propagation();
                shell.dismiss_addons_overlays(cx);
            }),
        )
        .child(
            div()
                .id("addons-popover-card")
                .absolute()
                .top(px(theme::PANEL_HEADER_HEIGHT_PX + 4.0))
                .right(px(12.0))
                .w(px(ADDONS_POPOVER_WIDTH_PX))
                .p_3()
                .rounded_lg()
                .bg(rgb(colors.bg_panel))
                .border_1()
                .border_color(rgb(colors.border_accent))
                .shadow_lg()
                .flex()
                .flex_col()
                .gap_2p5()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_shell, _, _window, cx| {
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .child("OwO Add-ons · Zero-Network Cockpit"),
                        )
                        .child(
                            div()
                                .id("addons-popover-close")
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .hover(|style| {
                                    style
                                        .bg(rgb(colors.bg_surface_hover))
                                        .text_color(rgb(colors.text_primary))
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        cx.stop_propagation();
                                        shell.dismiss_addons_overlays(cx);
                                    }),
                                )
                                .child("×"),
                        ),
                )
                .child(rows)
                .child(
                    div()
                        .pt_1p5()
                        .border_t_1()
                        .border_color(rgb(colors.border_subtle))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .child("Keep drawer minimal?"),
                        )
                        .child(
                            div()
                                .id("addons-popover-hide-plus")
                                .px_2()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .text_xs()
                                .bg(rgb(colors.bg_surface))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .text_color(rgb(colors.text_secondary))
                                .hover(|style| {
                                    style
                                        .bg(rgb(colors.bg_surface_hover))
                                        .border_color(rgb(colors.border_accent))
                                        .text_color(rgb(colors.text_primary))
                                })
                                .tooltip(simple_tooltip_builder(
                                    "Hide the '+' button (re-enable anytime in Settings)",
                                    colors,
                                ))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        cx.stop_propagation();
                                        shell.set_hide_uninstalled_addons(true, cx);
                                    }),
                                )
                                .child("Hide uninstalled add-ons"),
                        ),
                ),
        )
}

/// Renders the centered zero-network Local Install Sheet shown when `OwO Control.app` is not installed.
///
/// Offers (a) opening a user PTY tab pre-typed (NEVER auto-executed) with the exact `brew install` command,
/// (b) copying the `brew` command, and (c) offline air-gap `.dmg` / `.owo-pkg` verification instructions.
pub(crate) fn render_addon_install_sheet_overlay(
    addon: OwOAddonId,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let brew_cmd = addon.brew_install_command();
    let airgap = addon.airgap_instructions();

    div()
        .id("addon-install-sheet-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.55))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, _, _window, cx| {
                cx.stop_propagation();
                shell.dismiss_addons_overlays(cx);
            }),
        )
        .child(
            div()
                .id("addon-install-sheet-card")
                .w(px(ADDON_SHEET_WIDTH_PX))
                .p_4()
                .rounded_lg()
                .bg(rgb(colors.bg_panel))
                .border_1()
                .border_color(rgb(colors.accent_primary))
                .shadow_lg()
                .flex()
                .flex_col()
                .gap_3()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_shell, _, _window, cx| {
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .child(format!("Install {} · Zero-Network Handoff", addon.display_name())),
                        )
                        .child(
                            div()
                                .id("addon-install-sheet-close")
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .hover(|style| {
                                    style
                                        .bg(rgb(colors.bg_surface_hover))
                                        .text_color(rgb(colors.text_primary))
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        cx.stop_propagation();
                                        shell.dismiss_addons_overlays(cx);
                                    }),
                                )
                                .child("×"),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .child("OwO Mux never downloads binaries or makes network requests. Review and run the Homebrew command in your own terminal, or verify an offline .dmg / .owo-pkg bundle."),
                )
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(addon.trust_badge()),
                )
                .child(
                    div()
                        .p_2p5()
                        .rounded_md()
                        .bg(rgb(colors.bg_window))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .child(brew_cmd),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .id("addon-sheet-open-terminal")
                                .px_3()
                                .py_1p5()
                                .rounded_md()
                                .cursor_pointer()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .bg(rgb(colors.bg_surface_active))
                                .border_1()
                                .border_color(rgb(colors.accent_primary))
                                .text_color(rgb(colors.text_primary))
                                .hover(|style| {
                                    style
                                        .bg(rgb(colors.bg_surface_hover))
                                        .border_color(rgb(colors.accent_primary_hover))
                                })
                                .tooltip(simple_tooltip_builder(
                                    "Opens a local shell tab with this command pre-typed — press Enter to run",
                                    colors,
                                ))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |shell, _, window, cx| {
                                        cx.stop_propagation();
                                        shell.open_pretyped_addon_terminal(addon, window, cx);
                                    }),
                                )
                                .child("Open Terminal (Pre-typed)"),
                        )
                        .child(
                            div()
                                .id("addon-sheet-copy-brew")
                                .px_3()
                                .py_1p5()
                                .rounded_md()
                                .cursor_pointer()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .bg(rgb(colors.bg_surface))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .text_color(rgb(colors.text_primary))
                                .hover(|style| {
                                    style
                                        .bg(rgb(colors.bg_surface_hover))
                                        .border_color(rgb(colors.border_accent))
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |shell, _, _window, cx| {
                                        cx.stop_propagation();
                                        shell.copy_addon_brew_command(addon, cx);
                                    }),
                                )
                                .child("Copy brew Command"),
                        ),
                )
                .child(
                    div()
                        .p_2p5()
                        .rounded_md()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_secondary))
                                .child("Air-Gap Offline Install (.dmg / .owo-pkg)"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .child(airgap),
                        ),
                ),
        )
}
