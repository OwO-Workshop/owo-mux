use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{Context, FontWeight, MouseButton, div, prelude::*, px, rgb};
use owo_mux_core::{
    CmdODoubleTapDetector, OwOAddonId, SpeakEventKind, SpeakEventUpdate, SpeakSnippet,
    SpeakSpeaker, SpeakStatus, SpeakTranscriptDetail, SpeakTranscriptMode,
    SpeakTranscriptSummary, ThemeColors, format_speak_duration, format_speak_timestamp_ms,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::{
    AddonLifecycleState, render_microphone_icon, render_speak_install_card, simple_tooltip_builder,
};
use crate::theme::ROW2_SUB_BAR_HEIGHT_PX;

/// Upper cap on transcript utterance rows rendered in one GPUI pass to preserve 120 Hz frame budgets.
const MAX_RENDERED_TRANSCRIPT_SEGMENTS: usize = 400;
/// Compact font size in logical pixels for segmented tab buttons inside the 304 px right drawer.
const FILTER_CHIP_FONT_PX: f32 = 11.0;
/// Compact metadata font size in logical pixels for shortcut badges, section headers, and timestamps.
const META_LABEL_FONT_PX: f32 = 10.0;
/// Deterministic baseline bar heights (in logical pixels) for the live dictation waveform indicator.
const WAVEFORM_BAR_HEIGHTS_PX: [f32; 17] = [
    6.0, 12.0, 22.0, 14.0, 28.0, 18.0, 32.0, 24.0, 16.0, 30.0, 20.0, 14.0, 26.0, 12.0, 18.0, 10.0,
    6.0,
];

/// Canonical sub-view tabs inside the `OwO Speak` `Dictation` right-drawer card (`Figma 41:6371`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SpeakFilterTab {
    /// Live `⌘O ×2` voice dictation card plus recent dictations with relative timestamps.
    #[default]
    Dictation,
    /// Dual-stream (`Me` / `Others`) meeting transcripts with timestamps.
    Meetings,
    /// Configured Sentinel Snippets (`trigger` -> `payload`) with Copy and Insert actions.
    Snippets,
}

impl SpeakFilterTab {
    /// Canonical ordered list of the three segmented sub-view tabs inside the `Dictation` drawer.
    pub(crate) const ALL: [Self; 3] = [Self::Dictation, Self::Meetings, Self::Snippets];

    /// Short segmented button label rendered in the tab strip.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Dictation => "Dictation",
            Self::Meetings => "Meetings",
            Self::Snippets => "Snippets",
        }
    }

    /// Stable GPUI element identifier for this segmented tab button.
    pub(crate) const fn element_id(self) -> &'static str {
        match self {
            Self::Dictation => "speak-filter-dictation",
            Self::Meetings => "speak-filter-meetings",
            Self::Snippets => "speak-filter-snippets",
        }
    }

    /// Returns `true` when `mode` belongs to this transcript sub-view.
    pub(crate) const fn matches_mode(self, mode: SpeakTranscriptMode) -> bool {
        match self {
            Self::Dictation => matches!(mode, SpeakTranscriptMode::Dictation),
            Self::Meetings => matches!(mode, SpeakTranscriptMode::Meeting),
            Self::Snippets => false,
        }
    }
}

/// Cached state for the `OwO Speak` `Dictation` right-drawer panel and `⌘O ×2` chord detector.
#[derive(Debug, Clone, Default)]
pub(crate) struct TranscriptsPanelState {
    /// True while an initial or explicit disconnected `control.sock` fetch is in flight.
    pub(crate) loading: bool,
    /// Last verified `OwO Speak` status response, or `None` when not connected.
    pub(crate) status: Option<SpeakStatus>,
    /// Bounded list of decrypted transcript summaries received over `control.sock`.
    pub(crate) transcripts: Vec<SpeakTranscriptSummary>,
    /// Bounded list of Sentinel Snippets received over `control.sock`.
    pub(crate) snippets: Vec<SpeakSnippet>,
    /// Active segmented sub-view tab (`Dictation`, `Meetings`, `Snippets`).
    pub(crate) filter_tab: SpeakFilterTab,
    /// Full read-only transcript detail fetched over `control.sock`.
    pub(crate) selected_detail: Option<SpeakTranscriptDetail>,
    /// Calm non-error message shown when `OwO Speak` is not running or a query failed.
    pub(crate) unavailable_message: Option<String>,
    /// Security refusal diagnostic shown when `lstat`, `0600`, or `getpeereid()` failed closed.
    pub(crate) security_error: Option<String>,
    /// Monotonic generation counter discarding stale background responses.
    pub(crate) generation: u64,
    /// Pure-Rust `⌘O` double-tap chord detector (hosted here to keep `cockpit_shell/mod.rs` untouched).
    pub(crate) cmd_o_detector: CmdODoubleTapDetector,
    /// True while live voice dictation is armed/listening via `⌘O ×2`.
    pub(crate) listening: bool,
    /// Monotonic `elapsed_ms` when the active `⌘O ×2` listening session started.
    pub(crate) listening_started_ms: Option<u64>,
    /// True while OwO Speak's floating-pill dictation is actively recording (`speak.state.changed`).
    pub(crate) pill_dictating: bool,
    /// Monotonic `elapsed_ms` when the active floating-pill dictation session started.
    pub(crate) pill_dictating_started_ms: Option<u64>,
    /// Optional live partial dictation text captured while listening.
    pub(crate) live_preview: Option<String>,
}

impl TranscriptsPanelState {
    /// Returns `true` when cached status, transcripts, or snippets are already populated (preventing loading flicker on background refreshes).
    pub(crate) fn has_loaded_data(&self) -> bool {
        self.status.is_some() || !self.transcripts.is_empty() || !self.snippets.is_empty()
    }

    /// Clears all cached decrypted transcript and snippet text from memory (called when disabling the tab).
    pub(crate) fn clear(&mut self) {
        self.loading = false;
        self.status = None;
        self.transcripts.clear();
        self.snippets.clear();
        self.selected_detail = None;
        self.unavailable_message = None;
        self.security_error = None;
        self.listening = false;
        self.listening_started_ms = None;
        self.pill_dictating = false;
        self.pill_dictating_started_ms = None;
        self.live_preview = None;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Switches the active sub-view tab and exits any open transcript detail view.
    pub(crate) fn set_filter_tab(&mut self, tab: SpeakFilterTab) {
        self.filter_tab = tab;
        self.selected_detail = None;
    }

    /// Returns back to the transcript list view without dropping the loaded list.
    pub(crate) fn close_detail(&mut self) {
        self.selected_detail = None;
        self.unavailable_message = None;
    }

    /// Toggles the live `⌘O ×2` listening state, returning the new `listening` value.
    pub(crate) fn toggle_listening(&mut self, now_ms: u64) -> bool {
        if self.listening {
            self.listening = false;
            self.listening_started_ms = None;
            false
        } else {
            self.listening = true;
            self.listening_started_ms = Some(now_ms);
            self.live_preview = None;
            true
        }
    }

    /// Stops live listening and returns any accumulated live preview text for insertion.
    pub(crate) fn stop_listening(&mut self) -> Option<String> {
        self.listening = false;
        self.listening_started_ms = None;
        self.live_preview.take()
    }

    /// Returns `true` when either `⌘O ×2` listening or OwO Speak floating-pill dictation is active.
    pub(crate) const fn is_live_dictating(&self) -> bool {
        self.listening || self.pill_dictating
    }

    /// Sets floating-pill dictation active state, preserving the initial start timestamp across repeated `true` updates.
    pub(crate) fn set_pill_dictating(&mut self, active: bool, now_ms: u64) {
        if active {
            if !self.pill_dictating {
                self.pill_dictating = true;
                self.pill_dictating_started_ms = Some(now_ms);
            }
        } else {
            self.pill_dictating = false;
            self.pill_dictating_started_ms = None;
        }
    }

    /// Applies one metadata-only `speak.*` event update from `owod`, returning `true` when live pill dictation state changed.
    pub(crate) fn apply_speak_event(&mut self, update: &SpeakEventUpdate, now_ms: u64) -> bool {
        let prev = self.pill_dictating;
        match update.kind {
            SpeakEventKind::StateChanged => {
                if let Some(dictating) = update.dictating {
                    self.set_pill_dictating(dictating, now_ms);
                }
            }
            SpeakEventKind::DictationCommitted => {
                self.set_pill_dictating(false, now_ms);
            }
            SpeakEventKind::MeetingState
            | SpeakEventKind::MeetingDetected
            | SpeakEventKind::Lagged => {
                if let Some(dictating) = update.dictating {
                    self.set_pill_dictating(dictating, now_ms);
                }
            }
        }
        self.pill_dictating != prev
    }

    /// Computes elapsed active dictation milliseconds relative to monotonic `now_ms`.
    pub(crate) fn listening_elapsed_ms(&self, now_ms: u64) -> u64 {
        let started = if self.listening {
            self.listening_started_ms
        } else if self.pill_dictating {
            self.pill_dictating_started_ms
        } else {
            None
        };
        started.map_or(0, |started| now_ms.saturating_sub(started))
    }
}

/// Resolves the readable single-line title for a transcript card (`title`, else `preview`, else formatted mode/id fallback).
pub(crate) fn format_speak_summary_title(item: &SpeakTranscriptSummary) -> String {
    if let Some(title) = item
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return title.to_string();
    }
    if let Some(preview) = item
        .preview
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return preview.to_string();
    }
    format!("{} · {}", item.mode.label(), item.id)
}

/// Formats elapsed listening milliseconds as `MM:SS.t` (e.g. `00:04.2`) for the live Dictation card.
pub(crate) fn format_listening_elapsed(elapsed_ms: u64) -> String {
    let total_tenths = elapsed_ms / 100;
    let tenths = total_tenths % 10;
    let total_secs = total_tenths / 10;
    let secs = total_secs % 60;
    let mins = total_secs / 60;
    format!("{mins:02}:{secs:02}.{tenths}")
}

/// Formats a Unix epoch timestamp (`updated_at_unix_ms`) as a compact relative timestamp (`just now`, `2m ago`, `3h ago`, `2d ago`).
pub(crate) fn format_relative_timestamp(updated_at_unix_ms: u64, now_unix_ms: u64) -> String {
    if updated_at_unix_ms == 0 || now_unix_ms <= updated_at_unix_ms {
        return "just now".to_string();
    }
    let delta_secs = now_unix_ms.saturating_sub(updated_at_unix_ms) / 1_000;
    if delta_secs < 60 {
        "just now".to_string()
    } else if delta_secs < 3_600 {
        format!("{}m ago", delta_secs / 60)
    } else if delta_secs < 86_400 {
        format!("{}h ago", delta_secs / 3_600)
    } else {
        format!("{}d ago", delta_secs / 86_400)
    }
}

/// Returns the ordered slice of recent transcript summaries matching `tab`.
pub(crate) fn recent_transcripts_for_tab(
    transcripts: &[SpeakTranscriptSummary],
    tab: SpeakFilterTab,
) -> Vec<&SpeakTranscriptSummary> {
    transcripts
        .iter()
        .filter(|item| tab.matches_mode(item.mode))
        .collect()
}

/// Returns the current wall-clock Unix epoch timestamp in milliseconds (or `0` if the system clock precedes the epoch).
fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Renders the `OwO Speak` `Dictation` right-drawer panel (`40px` sub-bar, `Dictation / Meetings / Snippets` tabs, live card, and `Recents`).
pub(crate) fn render_transcripts_tab_content(
    state: &TranscriptsPanelState,
    addons: &AddonLifecycleState,
    now_ms: u64,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    if !addons.is_installed(OwOAddonId::Speak) {
        return render_speak_install_card(addons, colors, cx).into_any_element();
    }

    let sub_bar = div()
        .id("dictation-drawer-sub-bar")
        .flex_shrink_0()
        .h(px(ROW2_SUB_BAR_HEIGHT_PX))
        .px_3()
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .bg(rgb(colors.bg_panel))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .min_w_0()
                .child(render_microphone_icon(colors.status_running, 14.0))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child("Dictation"),
                ),
        )
        .child(
            div()
                .id("dictation-cmd-o-hint-badge")
                .flex_shrink_0()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .cursor_pointer()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(if state.listening {
                    colors.status_running
                } else {
                    colors.border_subtle
                }))
                .text_size(px(META_LABEL_FONT_PX))
                .text_color(rgb(if state.listening {
                    colors.status_running
                } else {
                    colors.text_muted
                }))
                .tooltip(simple_tooltip_builder(
                    "Double-tap ⌘O to arm or stop voice dictation",
                    colors,
                ))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.trigger_cmd_o_dictation(window, cx);
                    }),
                )
                .child("⌘O ×2"),
        );

    let filter_strip = if state.selected_detail.is_none() {
        Some(render_speak_filter_strip(state, colors, cx).into_any_element())
    } else {
        None
    };

    let body = if let Some(detail) = &state.selected_detail {
        render_transcript_detail_view(detail, colors, cx).into_any_element()
    } else if let Some(sec_err) = &state.security_error {
        div()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .p_2p5()
                    .rounded_md()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.status_error))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(colors.status_error))
                            .child("Bridge Refused (Fail-Closed Security Check)"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(colors.text_secondary))
                            .child(sec_err.clone()),
                    ),
            )
            .into_any_element()
    } else if state.status.is_none() && !state.loading && !state.is_live_dictating() {
        let message = state
            .unavailable_message
            .clone()
            .unwrap_or_else(|| "OwO Speak control.sock is not listening yet.".to_string());
        div()
            .id("speak-socket-off-empty-state")
            .flex_1()
            .w_full()
            .h_full()
            .min_w_0()
            .min_h_0()
            .p_4()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .text_center()
            .gap_2()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_center()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(colors.text_primary))
                    .child("Enable OwO Speak Local Query Socket"),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_center()
                    .text_xs()
                    .text_color(rgb(colors.text_secondary))
                    .child(message),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_center()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child("In OwO Speak, turn on \"Allow OwO Mux Local Query Socket (control.sock)\" (or set mux_control_socket_enabled = true in ~/.config/owo/speak.toml). OwO Mux connects automatically (or press ⌘R)."),
            )
            .child(
                div()
                    .id("speak-launch-app-btn")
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
                        "Launch OwO Speak in the background and reconnect control.sock",
                        colors,
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|shell, _, _window, cx| {
                            cx.stop_propagation();
                            shell.launch_owo_speak_and_repoll(cx);
                        }),
                    )
                    .child("Launch OwO Speak"),
            )
            .into_any_element()
    } else if state.filter_tab == SpeakFilterTab::Snippets {
        render_snippets_list_view(&state.snippets, colors, cx).into_any_element()
    } else {
        let filtered = recent_transcripts_for_tab(&state.transcripts, state.filter_tab);
        let now_unix_ms = current_unix_ms();
        let show_live_card = state.filter_tab == SpeakFilterTab::Dictation;
        if filtered.is_empty() && !state.loading && !show_live_card {
            super::render_empty_state_panel(
                super::EmptyStatePanelSpec {
                    id: "speak-transcripts-empty-state",
                    heading: None,
                    body: gpui::SharedString::from("No meetings recorded yet."),
                    action_id: "speak-transcripts-empty-refresh-button",
                    action_label: "Refresh",
                    action_tooltip: "Refresh OwO Speak transcripts",
                    action_border_color: None,
                },
                colors,
                |shell, _window, cx| shell.refresh_speak_transcripts(cx),
                cx,
            )
            .into_any_element()
        } else {
            let inline_banner = state.unavailable_message.as_ref().map(|msg| {
                div()
                    .mx_2p5()
                    .mt_2()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.context_warn))
                    .text_xs()
                    .text_color(rgb(colors.text_secondary))
                    .child(msg.clone())
            });
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .when_some(inline_banner, |el, banner| el.child(banner))
                .when(show_live_card, |el| {
                    el.child(render_live_dictation_card(state, now_ms, colors, cx))
                })
                .child(if filtered.is_empty() && !state.loading {
                    super::render_empty_state_panel(
                        super::EmptyStatePanelSpec {
                            id: "speak-transcripts-empty-state",
                            heading: None,
                            body: gpui::SharedString::from(
                                "No recent dictations yet · Double-tap ⌘O to speak.",
                            ),
                            action_id: "speak-transcripts-empty-refresh-button",
                            action_label: "Refresh",
                            action_tooltip: "Refresh OwO Speak transcripts",
                            action_border_color: None,
                        },
                        colors,
                        |shell, _window, cx| shell.refresh_speak_transcripts(cx),
                        cx,
                    )
                    .into_any_element()
                } else {
                    render_transcript_list_view(
                        &filtered,
                        state.filter_tab,
                        now_unix_ms,
                        colors,
                        cx,
                    )
                    .into_any_element()
                })
                .into_any_element()
        }
    };

    div()
        .id("transcripts-tab-panel")
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .child(sub_bar)
        .when_some(filter_strip, |el, strip| el.child(strip))
        .child(body)
        .into_any_element()
}

/// Renders the compact 3-tab segmented bar (`Dictation`, `Meetings`, `Snippets`) with zero routing pills.
fn render_speak_filter_strip(
    state: &TranscriptsPanelState,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let dictations_count = state
        .transcripts
        .iter()
        .filter(|item| item.mode == SpeakTranscriptMode::Dictation)
        .count();
    let meetings_count = state
        .transcripts
        .iter()
        .filter(|item| item.mode == SpeakTranscriptMode::Meeting)
        .count();
    let snippets_count = state.snippets.len();

    let mut strip = div()
        .id("speak-filter-strip")
        .flex_shrink_0()
        .px_2p5()
        .py_1p5()
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .flex()
        .items_center()
        .gap_1p5();

    for tab in SpeakFilterTab::ALL {
        let active = state.filter_tab == tab;
        let count = match tab {
            SpeakFilterTab::Dictation => dictations_count,
            SpeakFilterTab::Meetings => meetings_count,
            SpeakFilterTab::Snippets => snippets_count,
        };
        let chip_label = if count > 0 {
            format!("{} {count}", tab.label())
        } else {
            tab.label().to_string()
        };
        strip = strip.child(
            div()
                .id(tab.element_id())
                .px_2()
                .py_0p5()
                .rounded_sm()
                .cursor_pointer()
                .text_size(px(FILTER_CHIP_FONT_PX))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .bg(if active {
                    gpui::rgba(crate::theme::rgba_with_alpha(colors.status_running, 0x24))
                } else {
                    gpui::rgba(crate::theme::rgba_with_alpha(colors.bg_window, 0xFF))
                })
                .border_1()
                .border_color(if active {
                    gpui::rgba(crate::theme::rgba_with_alpha(colors.status_running, 0x70))
                } else {
                    gpui::rgba(crate::theme::rgba_with_alpha(colors.border_subtle, 0xFF))
                })
                .text_color(if active {
                    rgb(colors.status_running)
                } else {
                    rgb(colors.text_secondary)
                })
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .border_color(rgb(colors.border_accent))
                        .text_color(rgb(colors.text_primary))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, _window, cx| {
                        cx.stop_propagation();
                        shell.select_speak_filter_tab(tab, cx);
                    }),
                )
                .child(chip_label),
        );
    }

    strip
}

/// Renders the live Dictation card (animated waveform when `⌘O ×2` or OwO Speak pill dictation is active, or calm ready status when idle).
fn render_live_dictation_card(
    state: &TranscriptsPanelState,
    now_ms: u64,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    if !state.is_live_dictating() {
        let status_summary = if let Some(status) = &state.status {
            let mode = if status.encrypted {
                "Encrypted"
            } else {
                "Local"
            };
            format!("READY · {mode} · ⌘O ×2")
        } else {
            "READY · ⌘O ×2 to dictate".to_string()
        };
        return div()
            .id("speak-live-dictation-card-idle")
            .flex_shrink_0()
            .mx_2p5()
            .mt_2p5()
            .px_2p5()
            .py_2()
            .rounded_md()
            .bg(rgb(colors.bg_surface))
            .border_1()
            .border_color(rgb(colors.border_subtle))
            .flex()
            .items_center()
            .gap_1p5()
            .min_w_0()
            .child(
                div()
                    .size(px(6.0))
                    .rounded_full()
                    .flex_shrink_0()
                    .bg(rgb(colors.status_running)),
            )
            .child(
                div()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(META_LABEL_FONT_PX))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(colors.text_secondary))
                    .child(status_summary),
            )
            .into_any_element();
    }

    let elapsed_ms = state.listening_elapsed_ms(now_ms);
    let elapsed_label = format_listening_elapsed(elapsed_ms);
    let phase = ((elapsed_ms / 120) as usize) % WAVEFORM_BAR_HEIGHTS_PX.len();
    let mut waveform = div()
        .id("speak-live-waveform")
        .h(px(36.0))
        .w_full()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(5.0));

    for idx in 0..WAVEFORM_BAR_HEIGHTS_PX.len() {
        let h_px = WAVEFORM_BAR_HEIGHTS_PX[(idx + phase) % WAVEFORM_BAR_HEIGHTS_PX.len()];
        waveform = waveform.child(
            div()
                .w(px(3.0))
                .h(px(h_px))
                .rounded_full()
                .bg(rgb(colors.status_running)),
        );
    }

    let is_cmd_o_armed = state.listening;
    let header_label = if is_cmd_o_armed {
        "● LISTENING · ⌘O (double-tap)"
    } else {
        "● DICTATING · OwO Speak"
    };
    let preview_copy = state
        .live_preview
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map_or_else(
            || {
                if is_cmd_o_armed {
                    "Speak now — inserts directly into the active terminal…".to_string()
                } else {
                    "OwO Speak pill active — transcript appears below when committed…".to_string()
                }
            },
            |text| format!("“{text}”"),
        );

    let footer = if is_cmd_o_armed {
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_size(px(META_LABEL_FONT_PX))
                    .text_color(rgb(colors.text_muted))
                    .child("⌘O again to stop & insert"),
            )
            .child(
                div()
                    .id("speak-dictation-done-btn")
                    .flex_shrink_0()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(colors.bg_surface_active))
                    .border_1()
                    .border_color(rgb(colors.status_running))
                    .text_size(px(META_LABEL_FONT_PX))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(colors.status_running))
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .tooltip(simple_tooltip_builder(
                        "Stop listening and insert into focused terminal",
                        colors,
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|shell, _, window, cx| {
                            cx.stop_propagation();
                            shell.stop_cmd_o_dictation_and_insert(window, cx);
                        }),
                    )
                    .child("Done ⏎"),
            )
            .into_any_element()
    } else {
        div()
            .w_full()
            .text_size(px(META_LABEL_FONT_PX))
            .text_color(rgb(colors.text_muted))
            .child("Finish in OwO Speak pill to commit")
            .into_any_element()
    };

    div()
        .id("speak-live-dictation-card")
        .flex_shrink_0()
        .mx_2p5()
        .mt_2p5()
        .p_2p5()
        .rounded_md()
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(rgb(colors.status_running))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap_1p5()
                .child(
                    div()
                        .text_size(px(META_LABEL_FONT_PX))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.status_running))
                        .child(header_label),
                )
                .child(
                    div()
                        .text_size(px(META_LABEL_FONT_PX))
                        .text_color(rgb(colors.text_muted))
                        .child(elapsed_label),
                ),
        )
        .child(waveform)
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_xs()
                .text_color(rgb(colors.text_primary))
                .child(preview_copy),
        )
        .child(footer)
        .into_any_element()
}

/// Renders the scrollable `RECENTS` list with relative timestamps (`2m ago`, `6m ago`) and zero routing pills.
fn render_transcript_list_view(
    transcripts: &[&SpeakTranscriptSummary],
    tab: SpeakFilterTab,
    now_unix_ms: u64,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let mut list = div()
        .id("transcripts-list-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p_2p5()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .id("speak-recents-header")
                .w_full()
                .px_0p5()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(META_LABEL_FONT_PX))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_muted))
                        .child("RECENTS"),
                )
                .child(
                    div()
                        .text_size(px(META_LABEL_FONT_PX))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_muted))
                        .child("TIMESTAMP"),
                ),
        );

    for (idx, item) in transcripts.iter().enumerate() {
        let raw_title = format_speak_summary_title(item);
        let display_title = if tab == SpeakFilterTab::Dictation {
            format!("“{raw_title}”")
        } else {
            raw_title
        };
        let secondary_preview = item
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .and_then(|title_trimmed| {
                item.preview
                    .as_deref()
                    .map(str::trim)
                    .filter(|p| !p.is_empty() && *p != title_trimmed)
                    .map(str::to_string)
            });
        let duration = format_speak_duration(item.duration_ms);
        let seg_label = if item.segment_count == 1 {
            "1 seg".to_string()
        } else {
            format!("{} segs", item.segment_count)
        };
        let left_meta = if item.mode == SpeakTranscriptMode::Dictation {
            match item.app_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(app) => format!("✓ inserted · {app}"),
                None => format!("✓ inserted · {duration}"),
            }
        } else {
            match item.app_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(app) => format!("{duration} · {seg_label} · {app}"),
                None => format!("{duration} · {seg_label}"),
            }
        };
        let timestamp_label = format_relative_timestamp(
            item.updated_at_unix_ms.max(item.created_at_unix_ms),
            now_unix_ms,
        );
        let transcript_id = item.id.clone();

        list = list.child(
            div()
                .id(("speak-transcript-row", idx))
                .p_2p5()
                .rounded_md()
                .cursor_pointer()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .hover(|style| {
                    style
                        .bg(rgb(colors.bg_surface_hover))
                        .border_color(rgb(colors.border_accent))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, _window, cx| {
                        cx.stop_propagation();
                        shell.open_speak_transcript(transcript_id.clone(), cx);
                    }),
                )
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .child(display_title),
                )
                .when_some(secondary_preview, |el, preview_text| {
                    el.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(rgb(colors.text_secondary))
                            .child(preview_text),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(META_LABEL_FONT_PX))
                                .text_color(rgb(if item.mode == SpeakTranscriptMode::Dictation {
                                    colors.status_running
                                } else {
                                    colors.text_muted
                                }))
                                .child(left_meta),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_size(px(META_LABEL_FONT_PX))
                                .text_color(rgb(colors.text_muted))
                                .child(timestamp_label),
                        ),
                ),
        );
    }

    list
}

/// Renders the scrollable list of Sentinel Snippets with one-click Copy and non-executing Insert actions.
fn render_snippets_list_view(
    snippets: &[SpeakSnippet],
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    if snippets.is_empty() {
        return super::render_empty_state_panel(
            super::EmptyStatePanelSpec {
                id: "speak-snippets-empty-state",
                heading: None,
                body: gpui::SharedString::from("No Sentinel Snippets configured yet in OwO Speak."),
                action_id: "speak-snippets-empty-refresh-button",
                action_label: "Refresh",
                action_tooltip: "Refresh OwO Speak snippets",
                action_border_color: None,
            },
            colors,
            |shell, _window, cx| shell.refresh_speak_transcripts(cx),
            cx,
        )
        .into_any_element();
    }

    let mut list = div()
        .id("speak-snippets-list-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p_2p5()
        .flex()
        .flex_col()
        .gap_1p5();

    for (idx, snippet) in snippets.iter().enumerate() {
        let copy_payload = snippet.payload.clone();
        let insert_payload = snippet.payload.clone();
        list = list.child(
            div()
                .id(("speak-snippet-row", idx))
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
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(crate::theme::contrasting_accent_fg(
                                    colors,
                                    colors.bg_surface,
                                )))
                                .child(snippet.trigger.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .id(("speak-snippet-copy", idx))
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .text_size(px(FILTER_CHIP_FONT_PX))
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
                                            "Copy snippet payload to clipboard",
                                            colors,
                                        ))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |shell, _, _window, cx| {
                                                cx.stop_propagation();
                                                shell.copy_speak_text(
                                                    copy_payload.clone(),
                                                    "Copied Sentinel Snippet",
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child("Copy"),
                                )
                                .child(
                                    div()
                                        .id(("speak-snippet-insert", idx))
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .text_size(px(FILTER_CHIP_FONT_PX))
                                        .font_weight(FontWeight::MEDIUM)
                                        .bg(rgb(colors.bg_surface_active))
                                        .border_1()
                                        .border_color(rgb(crate::theme::contrasting_accent_ui(
                                            colors,
                                            colors.bg_surface_active,
                                        )))
                                        .text_color(rgb(colors.text_primary))
                                        .hover(|style| {
                                            style
                                                .bg(rgb(colors.bg_surface_hover))
                                                .border_color(rgb(colors.accent_primary_hover))
                                        })
                                        .tooltip(simple_tooltip_builder(
                                            "Pre-type snippet into active terminal (never auto-executes)",
                                            colors,
                                        ))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |shell, _, _window, cx| {
                                                cx.stop_propagation();
                                                shell.insert_speak_text_into_active_terminal(
                                                    insert_payload.clone(),
                                                    "Inserted Sentinel Snippet into terminal",
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child("Insert"),
                                ),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_xs()
                        .text_color(rgb(colors.text_primary))
                        .child(snippet.payload.clone()),
                ),
        );
    }

    list.into_any_element()
}

/// Renders the bounded read-only detail viewer for a single fetched `OwO Speak` dictation or meeting with Copy and Insert actions.
fn render_transcript_detail_view(
    detail: &SpeakTranscriptDetail,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let heading = detail
        .title
        .clone()
        .unwrap_or_else(|| format!("{} · {}", detail.mode.label(), detail.id));
    let copy_text = if detail.markdown.trim().is_empty() {
        detail.clean_text.clone()
    } else {
        detail.markdown.clone()
    };
    let insert_text = if detail.clean_text.trim().is_empty() {
        detail.markdown.clone()
    } else {
        detail.clean_text.clone()
    };

    let mut content = div()
        .id("transcript-detail-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p_2p5()
        .flex()
        .flex_col()
        .gap_1p5();

    let render_clean_text_card = detail.segments.is_empty()
        || (detail.mode == SpeakTranscriptMode::Dictation && !detail.clean_text.trim().is_empty());

    if render_clean_text_card {
        content = content.child(
            div()
                .p_2p5()
                .rounded_md()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .text_xs()
                .text_color(rgb(colors.text_primary))
                .child(detail.clean_text.clone()),
        );
    } else {
        for segment in detail
            .segments
            .iter()
            .take(MAX_RENDERED_TRANSCRIPT_SEGMENTS)
        {
            let speaker_color = match segment.speaker {
                SpeakSpeaker::Me => crate::theme::contrasting_accent_fg(colors, colors.bg_surface),
                SpeakSpeaker::Others => {
                    if crate::theme::wcag_contrast_ratio(
                        crate::theme::rgb_from_u32(colors.border_accent),
                        crate::theme::rgb_from_u32(colors.bg_surface),
                    ) >= 4.5
                    {
                        colors.border_accent
                    } else {
                        crate::theme::contrasting_accent_fg(colors, colors.bg_surface)
                    }
                }
                SpeakSpeaker::Speaker(_) => colors.text_secondary,
            };
            let header_label = format!(
                "[{}] {}",
                format_speak_timestamp_ms(segment.start_ms),
                segment.speaker.label()
            );
            content = content.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(speaker_color))
                            .child(header_label),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(colors.text_primary))
                            .child(segment.text.clone()),
                    ),
            );
        }
        if detail.segments.len() > MAX_RENDERED_TRANSCRIPT_SEGMENTS {
            content = content.child(
                div()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child(format!(
                        "Showing first {MAX_RENDERED_TRANSCRIPT_SEGMENTS} of {} segments · Use Copy for full text.",
                        detail.segments.len()
                    )),
            );
        }
    }

    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(
            div()
                .flex_shrink_0()
                .px_2p5()
                .py_1p5()
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .items_center()
                .justify_between()
                .gap_1p5()
                .child(
                    div()
                        .id("transcript-detail-back")
                        .flex_shrink_0()
                        .px_1p5()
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
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.close_speak_transcript_detail(cx);
                            }),
                        )
                        .child("← Back"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child(heading),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .id("transcript-detail-copy-snippet")
                                .px_1p5()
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
                                    "Copy transcript text to clipboard",
                                    colors,
                                ))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |shell, _, _window, cx| {
                                        cx.stop_propagation();
                                        shell.copy_speak_text(
                                            copy_text.clone(),
                                            "Copied transcript",
                                            cx,
                                        );
                                    }),
                                )
                                .child("Copy"),
                        )
                        .child(
                            div()
                                .id("transcript-detail-insert")
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .bg(rgb(colors.bg_surface_active))
                                .border_1()
                                .border_color(rgb(crate::theme::contrasting_accent_ui(
                                    colors,
                                    colors.bg_surface_active,
                                )))
                                .text_color(rgb(colors.text_primary))
                                .hover(|style| {
                                    style
                                        .bg(rgb(colors.bg_surface_hover))
                                        .border_color(rgb(colors.accent_primary_hover))
                                })
                                .tooltip(simple_tooltip_builder(
                                    "Pre-type clean text into active terminal (never auto-executes)",
                                    colors,
                                ))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |shell, _, _window, cx| {
                                        cx.stop_propagation();
                                        shell.insert_speak_text_into_active_terminal(
                                            insert_text.clone(),
                                            "Inserted transcript into terminal",
                                            cx,
                                        );
                                    }),
                                )
                                .child("Insert"),
                        ),
                ),
        )
        .child(content)
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{
        SpeakEventKind, SpeakEventUpdate, SpeakTranscriptMode, SpeakTranscriptSummary,
    };

    use super::{
        SpeakFilterTab, TranscriptsPanelState, format_listening_elapsed, format_relative_timestamp,
        format_speak_summary_title, recent_transcripts_for_tab,
    };

    fn sample_summary(id: &str, mode: SpeakTranscriptMode, updated_ms: u64) -> SpeakTranscriptSummary {
        SpeakTranscriptSummary {
            id: id.into(),
            mode,
            created_at_unix_ms: updated_ms,
            updated_at_unix_ms: updated_ms,
            title: Some(format!("Title {id}")),
            preview: Some(format!("Preview {id}")),
            app_name: Some("owo-mux".into()),
            segment_count: 2,
            duration_ms: 15_000,
        }
    }

    #[test]
    fn speak_summary_title_prefers_title_then_preview_then_mode_id_fallback() {
        let with_title = SpeakTranscriptSummary {
            id: "rec-1".into(),
            mode: SpeakTranscriptMode::Meeting,
            created_at_unix_ms: 100,
            updated_at_unix_ms: 200,
            title: Some("Weekly Sync".into()),
            preview: Some("Preview text".into()),
            app_name: None,
            segment_count: 2,
            duration_ms: 15_000,
        };
        assert_eq!(format_speak_summary_title(&with_title), "Weekly Sync");

        let mut with_preview = with_title.clone();
        with_preview.title = None;
        assert_eq!(format_speak_summary_title(&with_preview), "Preview text");

        let mut fallback = with_title;
        fallback.title = None;
        fallback.preview = None;
        fallback.mode = SpeakTranscriptMode::Dictation;
        assert_eq!(format_speak_summary_title(&fallback), "Dictation · rec-1");
    }

    #[test]
    fn speak_filter_tab_exposes_three_canonical_views_and_filters_recents() {
        assert_eq!(
            SpeakFilterTab::ALL,
            [
                SpeakFilterTab::Dictation,
                SpeakFilterTab::Meetings,
                SpeakFilterTab::Snippets,
            ]
        );
        assert_eq!(SpeakFilterTab::default(), SpeakFilterTab::Dictation);
        assert!(SpeakFilterTab::Dictation.matches_mode(SpeakTranscriptMode::Dictation));
        assert!(!SpeakFilterTab::Dictation.matches_mode(SpeakTranscriptMode::Meeting));
        assert!(SpeakFilterTab::Meetings.matches_mode(SpeakTranscriptMode::Meeting));
        assert!(!SpeakFilterTab::Meetings.matches_mode(SpeakTranscriptMode::Dictation));
        assert!(!SpeakFilterTab::Snippets.matches_mode(SpeakTranscriptMode::Dictation));

        let items = vec![
            sample_summary("d1", SpeakTranscriptMode::Dictation, 1_000),
            sample_summary("m1", SpeakTranscriptMode::Meeting, 2_000),
            sample_summary("d2", SpeakTranscriptMode::Dictation, 3_000),
        ];
        let dictations = recent_transcripts_for_tab(&items, SpeakFilterTab::Dictation);
        assert_eq!(dictations.len(), 2);
        assert_eq!(dictations[0].id, "d1");
        assert_eq!(dictations[1].id, "d2");
        let meetings = recent_transcripts_for_tab(&items, SpeakFilterTab::Meetings);
        assert_eq!(meetings.len(), 1);
        assert_eq!(meetings[0].id, "m1");
        assert!(recent_transcripts_for_tab(&items, SpeakFilterTab::Snippets).is_empty());

        let mut state = TranscriptsPanelState::default();
        assert!(!state.has_loaded_data());
        state.set_filter_tab(SpeakFilterTab::Snippets);
        assert_eq!(state.filter_tab, SpeakFilterTab::Snippets);
    }

    #[test]
    fn listening_state_elapsed_and_relative_timestamps_format_cleanly() {
        let mut state = TranscriptsPanelState::default();
        assert!(!state.listening);
        assert!(state.toggle_listening(5_000));
        assert_eq!(state.listening_elapsed_ms(9_250), 4_250);
        assert_eq!(format_listening_elapsed(4_250), "00:04.2");
        assert_eq!(format_listening_elapsed(65_400), "01:05.4");
        state.live_preview = Some("Run workspace tests".into());
        assert_eq!(
            state.stop_listening().as_deref(),
            Some("Run workspace tests")
        );
        assert!(!state.listening);

        let now = 1_700_000_000_000;
        assert_eq!(format_relative_timestamp(now, now), "just now");
        assert_eq!(format_relative_timestamp(now - 30_000, now), "just now");
        assert_eq!(format_relative_timestamp(now - 120_000, now), "2m ago");
        assert_eq!(format_relative_timestamp(now - 7_200_000, now), "2h ago");
        assert_eq!(format_relative_timestamp(now - 172_800_000, now), "2d ago");
    }

    #[test]
    fn dictation_header_uses_vector_mic_icon_and_keeps_filter_strip_visible_when_disconnected() {
        let source = include_str!("transcripts.rs");
        let prod = source
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .unwrap_or(source);
        assert!(
            prod.contains("render_microphone_icon(colors.status_running, 14.0)"),
            "Dictation drawer sub-bar must render the emerald vector microphone icon"
        );
        assert!(
            !prod.contains("\"◎\""),
            "Dictation drawer sub-bar must not fall back to hollow Unicode ◎"
        );
        let strip_block = prod
            .split("let filter_strip = ")
            .nth(1)
            .and_then(|rest| rest.split("let body = ").next())
            .unwrap_or("");
        assert!(
            strip_block.contains("render_speak_filter_strip"),
            "Dictation drawer must mount render_speak_filter_strip"
        );
        assert!(
            !strip_block.contains("state.status.is_some()"),
            "Dictation/Meetings/Snippets filter strip must stay visible even when OwO Speak is disconnected"
        );
    }

    #[test]
    fn dictation_sub_bar_omits_redundant_status_dot() {
        let source = include_str!("transcripts.rs");
        let prod = source
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .unwrap_or(source);
        let sub_bar_block = prod
            .split("let sub_bar = ")
            .nth(1)
            .and_then(|rest| rest.split("let filter_strip = ").next())
            .unwrap_or("");
        assert!(
            sub_bar_block.contains("\"dictation-drawer-sub-bar\""),
            "Dictation drawer must mount dictation-drawer-sub-bar"
        );
        assert!(
            !sub_bar_block.contains("size(px(6.0))") && !prod.contains("status_dot_color"),
            "Col 3 Dictation sub-bar must not render the retired 6px status dot"
        );
    }

    #[test]
    fn idle_dictation_card_omits_dictate_button_and_pill_events_drive_live_state() {
        let source = include_str!("transcripts.rs");
        let prod = source
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .unwrap_or(source);
        assert!(
            !prod.contains("speak-dictation-start-btn"),
            "Dictation idle card must not render speak-dictation-start-btn"
        );
        assert!(
            !prod.contains(".child(\"Dictate\")"),
            "Dictation idle card must not render a Dictate button"
        );

        let mut state = TranscriptsPanelState::default();
        assert!(!state.is_live_dictating());
        assert_eq!(state.listening_elapsed_ms(1_000), 0);

        let start = SpeakEventUpdate {
            kind: SpeakEventKind::StateChanged,
            dictating: Some(true),
            meeting_active: None,
            record_id: None,
            needs_refresh: true,
        };
        assert!(state.apply_speak_event(&start, 2_000));
        assert!(state.pill_dictating);
        assert!(!state.listening);
        assert!(state.is_live_dictating());
        assert_eq!(state.listening_elapsed_ms(5_400), 3_400);

        assert!(!state.apply_speak_event(&start, 4_000));
        assert_eq!(state.listening_elapsed_ms(5_400), 3_400);

        let stop = SpeakEventUpdate {
            kind: SpeakEventKind::StateChanged,
            dictating: Some(false),
            meeting_active: None,
            record_id: None,
            needs_refresh: true,
        };
        assert!(state.apply_speak_event(&stop, 6_000));
        assert!(!state.pill_dictating);
        assert!(!state.is_live_dictating());
        assert_eq!(state.listening_elapsed_ms(6_500), 0);

        assert!(state.apply_speak_event(&start, 7_000));
        assert!(state.is_live_dictating());
        let committed = SpeakEventUpdate {
            kind: SpeakEventKind::DictationCommitted,
            dictating: None,
            meeting_active: None,
            record_id: Some("rec-42".into()),
            needs_refresh: true,
        };
        assert!(state.apply_speak_event(&committed, 9_000));
        assert!(!state.pill_dictating);
        assert!(!state.is_live_dictating());
        assert_eq!(state.listening_elapsed_ms(9_500), 0);

        assert!(state.apply_speak_event(&start, 10_000));
        state.clear();
        assert!(!state.pill_dictating);
        assert_eq!(state.pill_dictating_started_ms, None);
    }
}
