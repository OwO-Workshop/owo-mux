use std::path::Path;

use gpui::{Context, FontWeight, MouseButton, div, prelude::*, rgb};
use owo_mux_core::{
    AddonLifecycleAction, OwOAddonId, ThemeColors, detect_owo_control_installed,
    detect_owo_speak_installed, is_macos_app_installed,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::simple_tooltip_builder;

/// Maximum characters preserved in a single-line inline error banner from `owo` / `brew` stderr.
const MAX_LIFECYCLE_ERROR_CHARS: usize = 180;

/// Maps an `OwOAddonId` to its deterministic index in `OwOAddonId::ALL`.
pub(crate) const fn addon_slot_index(addon: OwOAddonId) -> usize {
    match addon {
        OwOAddonId::Speak => 0,
        OwOAddonId::Control => 1,
        OwOAddonId::Hardware => 2,
        OwOAddonId::Harness => 3,
    }
}

/// Inline per-addon local installation cache, background lifecycle progress, error text, and `Learn more` state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AddonLifecycleState {
    /// Active background `Install` or `Uninstall` operation for each `OwOAddonId::ALL` slot.
    pub(crate) busy: [Option<AddonLifecycleAction>; 4],
    /// Concise sanitized error message from the most recent failed action for each slot.
    pub(crate) last_error: [Option<String>; 4],
    /// Inline expandable `Learn more` state for each slot (zero popup modals).
    pub(crate) learn_more_expanded: [bool; 4],
    /// Cached passive local install flags aligned with `OwOAddonId::ALL`.
    pub(crate) installed_flags: [bool; 4],
}

impl AddonLifecycleState {
    /// Returns the cached local installation status for `addon`.
    pub(crate) const fn is_installed(&self, addon: OwOAddonId) -> bool {
        self.installed_flags[addon_slot_index(addon)]
    }

    /// Updates the cached local installation status for `addon`.
    pub(crate) fn set_installed(&mut self, addon: OwOAddonId, installed: bool) {
        self.installed_flags[addon_slot_index(addon)] = installed;
    }

    /// Returns any currently running background lifecycle action for `addon`.
    pub(crate) const fn busy_action(&self, addon: OwOAddonId) -> Option<AddonLifecycleAction> {
        self.busy[addon_slot_index(addon)]
    }

    /// Returns the concise inline status label (`"Installing…"` / `"Uninstalling…"`) when `addon` is busy.
    pub(crate) const fn busy_label(&self, addon: OwOAddonId) -> Option<&'static str> {
        match self.busy[addon_slot_index(addon)] {
            Some(action) => Some(action.busy_label()),
            None => None,
        }
    }

    /// Sets or clears the active background lifecycle action for `addon`.
    pub(crate) fn set_busy(&mut self, addon: OwOAddonId, action: Option<AddonLifecycleAction>) {
        self.busy[addon_slot_index(addon)] = action;
    }

    /// Returns the most recent sanitized inline error message for `addon`, if any.
    pub(crate) fn last_error(&self, addon: OwOAddonId) -> Option<&str> {
        self.last_error[addon_slot_index(addon)].as_deref()
    }

    /// Sets or clears the inline error message for `addon`.
    pub(crate) fn set_last_error(&mut self, addon: OwOAddonId, error: Option<String>) {
        self.last_error[addon_slot_index(addon)] = error;
    }

    /// Returns `true` when the inline `Learn more` detail block is expanded for `addon`.
    pub(crate) const fn is_learn_more_expanded(&self, addon: OwOAddonId) -> bool {
        self.learn_more_expanded[addon_slot_index(addon)]
    }

    /// Toggles the inline `Learn more` detail block for `addon`.
    pub(crate) fn toggle_learn_more(&mut self, addon: OwOAddonId) {
        let idx = addon_slot_index(addon);
        self.learn_more_expanded[idx] = !self.learn_more_expanded[idx];
    }

    /// Passively refreshes cached local installation flags for all four first-party OwO add-ons (zero network).
    pub(crate) fn refresh_installed_statuses(
        &mut self,
        home_dir: Option<&Path>,
        current_exe: Option<&Path>,
        explicit_speak_socket: Option<&str>,
    ) {
        for (idx, addon) in OwOAddonId::ALL.into_iter().enumerate() {
            self.installed_flags[idx] =
                is_addon_locally_installed(addon, home_dir, current_exe, explicit_speak_socket);
        }
    }
}

/// Passively checks whether an OwO Line sibling add-on is present locally (zero network).
pub(crate) fn is_addon_locally_installed(
    addon: OwOAddonId,
    home_dir: Option<&Path>,
    current_exe: Option<&Path>,
    explicit_speak_socket: Option<&str>,
) -> bool {
    match addon {
        OwOAddonId::Speak => {
            detect_owo_speak_installed(home_dir, current_exe, explicit_speak_socket)
        }
        OwOAddonId::Control => detect_owo_control_installed(home_dir),
        OwOAddonId::Hardware => addon
            .macos_app_bundle_name()
            .is_some_and(|bundle| is_macos_app_installed(bundle, home_dir)),
        OwOAddonId::Harness => home_dir.is_some_and(|home| {
            let owo_home = owo_mux_core::resolve_owo_home_from_env(
                std::env::var("OWO_HOME").ok().as_deref(),
                home,
            );
            owo_home.join("harness").is_dir()
        }),
    }
}

/// Returns `true` when `line` starts with ASCII `prefix` regardless of case without panicking on UTF-8 boundaries.
fn starts_with_ignore_ascii_case(line: &str, prefix: &str) -> bool {
    line.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// Normalizes a single subprocess output line by collapsing control chars/whitespace and capping length.
fn clean_lifecycle_error_line(raw: &str) -> String {
    let mut cleaned = String::new();
    let mut prev_space = false;
    let mut char_count = 0usize;
    for ch in raw.chars() {
        let mapped = if ch.is_control() { ' ' } else { ch };
        if mapped == ' ' {
            if cleaned.is_empty() || prev_space {
                continue;
            }
            prev_space = true;
            cleaned.push(' ');
        } else {
            prev_space = false;
            cleaned.push(mapped);
        }
        char_count += 1;
        if char_count >= MAX_LIFECYCLE_ERROR_CHARS {
            break;
        }
    }
    cleaned.trim().to_string()
}

/// Extracts a concise single-line sanitized diagnostic from subprocess stderr/stdout without panicking (`RULE-025`).
pub(crate) fn sanitize_lifecycle_error_output(
    stderr: &[u8],
    stdout: &[u8],
    fallback: &str,
) -> String {
    let stderr_text = String::from_utf8_lossy(stderr);
    let stdout_text = String::from_utf8_lossy(stdout);
    let mut last_non_banner: Option<String> = None;
    let mut last_non_empty: Option<String> = None;

    for raw in stderr_text.lines().chain(stdout_text.lines()) {
        let cleaned = clean_lifecycle_error_line(raw);
        if cleaned.is_empty() {
            continue;
        }
        if starts_with_ignore_ascii_case(&cleaned, "error:") {
            return cleaned;
        }
        let is_banner_or_warning =
            cleaned.starts_with("==>") || starts_with_ignore_ascii_case(&cleaned, "warning:");
        if !is_banner_or_warning {
            last_non_banner = Some(cleaned.clone());
        }
        last_non_empty = Some(cleaned);
    }

    last_non_banner
        .or(last_non_empty)
        .unwrap_or_else(|| fallback.to_string())
}

/// Renders the inline install card directly under the flush Context Tile Grid when `Dictation` is selected and `OwO Speak` is not installed.
pub(crate) fn render_speak_install_card(
    lifecycle: &AddonLifecycleState,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let busy = lifecycle.busy_action(OwOAddonId::Speak);
    let install_label = busy.map_or("Install OwO Speak", AddonLifecycleAction::busy_label);
    let expanded = lifecycle.is_learn_more_expanded(OwOAddonId::Speak);
    let error = lifecycle.last_error(OwOAddonId::Speak).map(str::to_string);

    let mut actions = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_1p5();
    actions = actions.child(
        div()
            .id("context-speak-install-button")
            .flex_shrink_0()
            .px_2p5()
            .py_1()
            .rounded_md()
            .when(busy.is_none(), |el| el.cursor_pointer())
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .bg(rgb(colors.bg_surface_active))
            .border_1()
            .border_color(rgb(colors.accent_primary))
            .text_color(rgb(colors.text_primary))
            .when(busy.is_none(), |el| {
                el.hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .border_color(rgb(colors.accent_primary_hover))
                })
                .tooltip(simple_tooltip_builder(
                    "Install OwO Speak automatically in the background",
                    colors,
                ))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, _window, cx| {
                        cx.stop_propagation();
                        shell.run_addon_lifecycle_action(
                            OwOAddonId::Speak,
                            AddonLifecycleAction::Install,
                            cx,
                        );
                    }),
                )
            })
            .child(install_label),
    );
    actions = actions.child(
        div()
            .id("context-speak-disable-button")
            .flex_shrink_0()
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .bg(rgb(colors.bg_window))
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
                "Hide the Dictation tile (re-enable anytime in Settings)",
                colors,
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, window, cx| {
                    cx.stop_propagation();
                    shell.disable_context_tile(OwOAddonId::Speak, Some(window), cx);
                }),
            )
            .child("Disable"),
    );
    actions = actions.child(render_learn_more_toggle(
        "context-speak-learn-more",
        OwOAddonId::Speak,
        expanded,
        colors,
        cx,
    ));

    render_inline_addon_card_shell(
        "speak-install-card",
        "OwO Speak",
        "Local voice dictation, encrypted meetings, and snippets.",
        actions,
        error,
        expanded.then_some(OwOAddonId::Speak),
        colors,
    )
}

/// Renders the inline `OwO Control` panel directly under the flush Context Tile Grid.
pub(crate) fn render_control_context_panel(
    lifecycle: &AddonLifecycleState,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let installed = lifecycle.is_installed(OwOAddonId::Control);
    let busy = lifecycle.busy_action(OwOAddonId::Control);
    let expanded = lifecycle.is_learn_more_expanded(OwOAddonId::Control);
    let error = lifecycle
        .last_error(OwOAddonId::Control)
        .map(str::to_string);

    let mut actions = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_1p5();

    if installed {
        actions = actions.child(
            div()
                .id("context-control-open-button")
                .flex_shrink_0()
                .px_2p5()
                .py_1()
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
                    "Open OwO Control (`owo ui config`) in a webview session",
                    colors,
                ))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.open_owo_control_webview(Some(window), cx);
                    }),
                )
                .child("Open OwO Control"),
        );
        actions = actions.child(
            div()
                .id("context-control-disable-button")
                .flex_shrink_0()
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .bg(rgb(colors.bg_window))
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
                    "Hide the OwO Control tile (re-enable anytime in Settings)",
                    colors,
                ))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.disable_context_tile(OwOAddonId::Control, Some(window), cx);
                    }),
                )
                .child("Disable"),
        );
        let uninstall_label = busy.map_or("Uninstall", AddonLifecycleAction::busy_label);
        actions = actions.child(
            div()
                .id("context-control-uninstall-button")
                .flex_shrink_0()
                .px_2()
                .py_1()
                .rounded_md()
                .when(busy.is_none(), |el| el.cursor_pointer())
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .bg(rgb(colors.bg_window))
                .border_1()
                .border_color(rgb(colors.status_error))
                .text_color(rgb(colors.status_error))
                .when(busy.is_none(), |el| {
                    el.hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .tooltip(simple_tooltip_builder(
                            "Uninstall OwO Control automatically in the background",
                            colors,
                        ))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.run_addon_lifecycle_action(
                                    OwOAddonId::Control,
                                    AddonLifecycleAction::Uninstall,
                                    cx,
                                );
                            }),
                        )
                })
                .child(uninstall_label),
        );
    } else {
        let install_label = busy.map_or("Install OwO Control", AddonLifecycleAction::busy_label);
        actions = actions.child(
            div()
                .id("context-control-install-button")
                .flex_shrink_0()
                .px_2p5()
                .py_1()
                .rounded_md()
                .when(busy.is_none(), |el| el.cursor_pointer())
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .bg(rgb(colors.bg_surface_active))
                .border_1()
                .border_color(rgb(colors.accent_primary))
                .text_color(rgb(colors.text_primary))
                .when(busy.is_none(), |el| {
                    el.hover(|style| {
                        style
                            .bg(rgb(colors.bg_surface_hover))
                            .border_color(rgb(colors.accent_primary_hover))
                    })
                    .tooltip(simple_tooltip_builder(
                        "Install OwO Control automatically in the background",
                        colors,
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|shell, _, _window, cx| {
                            cx.stop_propagation();
                            shell.run_addon_lifecycle_action(
                                OwOAddonId::Control,
                                AddonLifecycleAction::Install,
                                cx,
                            );
                        }),
                    )
                })
                .child(install_label),
        );
        actions = actions.child(
            div()
                .id("context-control-disable-button")
                .flex_shrink_0()
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .bg(rgb(colors.bg_window))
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
                    "Hide the OwO Control tile (re-enable anytime in Settings)",
                    colors,
                ))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.disable_context_tile(OwOAddonId::Control, Some(window), cx);
                    }),
                )
                .child("Disable"),
        );
    }

    actions = actions.child(render_learn_more_toggle(
        "context-control-learn-more",
        OwOAddonId::Control,
        expanded,
        colors,
        cx,
    ));

    render_inline_addon_card_shell(
        "control-context-card",
        "OwO Control",
        OwOAddonId::Control.summary(),
        actions,
        error,
        expanded.then_some(OwOAddonId::Control),
        colors,
    )
}

/// Renders a subtle inline `Learn more` / `Hide details` toggle button that expands details inside the card with zero popups.
fn render_learn_more_toggle(
    id: &'static str,
    addon: OwOAddonId,
    expanded: bool,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_shrink_0()
        .px_1p5()
        .py_1()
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
            cx.listener(move |shell, _, _window, cx| {
                cx.stop_propagation();
                shell.toggle_addon_learn_more(addon, cx);
            }),
        )
        .child(if expanded {
            "Hide details"
        } else {
            "Learn more"
        })
}

/// Shared layout container for inline Context Drawer sibling-app install/manage cards (`RULE-027`).
fn render_inline_addon_card_shell(
    id: &'static str,
    title: &'static str,
    subtitle: &'static str,
    actions: impl IntoElement,
    error: Option<String>,
    expanded_addon: Option<OwOAddonId>,
    colors: ThemeColors,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_1()
        .min_h_0()
        .w_full()
        .min_w_0()
        .overflow_y_scroll()
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .w_full()
                .min_w_0()
                .p_3()
                .rounded_md()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .flex_col()
                .gap_2p5()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .child(title),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(colors.text_secondary))
                                .child(subtitle),
                        ),
                )
                .child(actions)
                .when_some(error, |el, message| {
                    el.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .p_2()
                            .rounded_sm()
                            .bg(rgb(colors.bg_window))
                            .border_1()
                            .border_color(rgb(colors.status_error))
                            .text_xs()
                            .text_color(rgb(colors.status_error))
                            .child(message),
                    )
                })
                .when_some(expanded_addon, |el, addon| {
                    el.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .pt_2()
                            .border_t_1()
                            .border_color(rgb(colors.border_subtle))
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .bg(rgb(colors.bg_window))
                                    .border_1()
                                    .border_color(rgb(colors.border_subtle))
                                    .text_xs()
                                    .text_color(rgb(colors.text_secondary))
                                    .child(addon.trust_badge()),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(rgb(colors.text_muted))
                                    .child(addon.airgap_instructions()),
                            ),
                    )
                }),
        )
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{AddonLifecycleAction, OwOAddonId};

    use super::{AddonLifecycleState, addon_slot_index, sanitize_lifecycle_error_output};

    #[test]
    fn addon_lifecycle_state_tracks_busy_errors_and_learn_more_independently() {
        let mut state = AddonLifecycleState::default();
        for (idx, addon) in OwOAddonId::ALL.into_iter().enumerate() {
            assert_eq!(addon_slot_index(addon), idx);
            assert!(!state.is_installed(addon));
            assert_eq!(state.busy_action(addon), None);
            assert_eq!(state.busy_label(addon), None);
            assert_eq!(state.last_error(addon), None);
            assert!(!state.is_learn_more_expanded(addon));
        }

        state.set_installed(OwOAddonId::Control, true);
        state.set_busy(OwOAddonId::Speak, Some(AddonLifecycleAction::Install));
        state.set_last_error(OwOAddonId::Hardware, Some("brew missing".to_string()));
        state.toggle_learn_more(OwOAddonId::Speak);

        assert!(state.is_installed(OwOAddonId::Control));
        assert_eq!(state.busy_label(OwOAddonId::Speak), Some("Installing…"));
        assert_eq!(state.last_error(OwOAddonId::Hardware), Some("brew missing"));
        assert!(state.is_learn_more_expanded(OwOAddonId::Speak));
        assert!(!state.is_learn_more_expanded(OwOAddonId::Control));

        state.toggle_learn_more(OwOAddonId::Speak);
        assert!(!state.is_learn_more_expanded(OwOAddonId::Speak));
    }

    #[test]
    fn sanitize_lifecycle_error_output_extracts_error_line_and_skips_homebrew_banners() {
        assert_eq!(
            sanitize_lifecycle_error_output(
                b"\n  Error:\x07  cask not found \nsecond",
                b"",
                "fallback"
            ),
            "Error: cask not found"
        );
        assert_eq!(
            sanitize_lifecycle_error_output(
                b"==> Auto-updating Homebrew...\nWarning: something\nError: Cask 'foo' is unavailable\n",
                b"",
                "fallback"
            ),
            "Error: Cask 'foo' is unavailable"
        );
        assert_eq!(
            sanitize_lifecycle_error_output(
                b"==> Auto-updating Homebrew...\nwarning: outdated tap\nerror: lowercase error line\nError: second error\n",
                b"",
                "fallback"
            ),
            "error: lowercase error line"
        );
        assert_eq!(
            sanitize_lifecycle_error_output(
                b"==> Auto-updating Homebrew...\nWarning: something\nfirst detail\nlast actionable detail\n",
                b"",
                "fallback"
            ),
            "last actionable detail"
        );
        assert_eq!(
            sanitize_lifecycle_error_output(
                b"==> Auto-updating Homebrew...\n",
                b"Error: stdout cask failure\n",
                "fallback"
            ),
            "Error: stdout cask failure"
        );
        assert_eq!(
            sanitize_lifecycle_error_output(
                b"==> Auto-updating Homebrew...\nWarning: only banners\n",
                b"",
                "fallback"
            ),
            "Warning: only banners"
        );
        assert_eq!(
            sanitize_lifecycle_error_output(b"   \n", b"stdout failure", "fallback"),
            "stdout failure"
        );
        assert_eq!(
            sanitize_lifecycle_error_output(b"", b"   ", "install exited with status 1"),
            "install exited with status 1"
        );
    }
}
