use gpui::{Context, FontWeight, MouseButton, div, prelude::*, px, rgb};
use owo_mux_core::{
    OwOAddonId, SpeakSnippet, SpeakSpeaker, SpeakStatus, SpeakTranscriptDetail,
    SpeakTranscriptMode, SpeakTranscriptSummary, ThemeColors, format_speak_duration,
    format_speak_timestamp_ms,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::{AddonLifecycleState, render_speak_install_card, simple_tooltip_builder};

/// Upper cap on transcript utterance rows rendered in one GPUI pass to preserve 120 Hz frame budgets.
const MAX_RENDERED_TRANSCRIPT_SEGMENTS: usize = 400;
/// Compact font size in logical pixels for filter-bar chips so all four segments fit cleanly inside the 296 px right drawer.
const FILTER_CHIP_FONT_PX: f32 = 11.0;

/// Active category filter inside the `OwO Speak` `Dictation` right-drawer tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SpeakFilterTab {
    /// Shows both dictations and meetings in newest-first order.
    #[default]
    All,
    /// Shows only push-to-talk / hands-free dictations.
    Dictations,
    /// Shows only dual-stream (`Me` / `Others`) meeting transcripts.
    Meetings,
    /// Shows configured Sentinel Snippets (`trigger` -> `payload`).
    Snippets,
}

impl SpeakFilterTab {
    /// Canonical ordered list of segmented filter tabs inside the `Dictation` drawer.
    pub(crate) const ALL: [Self; 4] = [Self::All, Self::Dictations, Self::Meetings, Self::Snippets];

    /// Short segmented button label rendered in the filter bar.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Dictations => "Dictations",
            Self::Meetings => "Meetings",
            Self::Snippets => "Snippets",
        }
    }

    /// Stable GPUI element identifier for this filter button.
    pub(crate) const fn element_id(self) -> &'static str {
        match self {
            Self::All => "speak-filter-all",
            Self::Dictations => "speak-filter-dictations",
            Self::Meetings => "speak-filter-meetings",
            Self::Snippets => "speak-filter-snippets",
        }
    }

    /// Returns `true` when `mode` matches this transcript list filter.
    pub(crate) const fn matches_mode(self, mode: SpeakTranscriptMode) -> bool {
        match self {
            Self::All => true,
            Self::Dictations => matches!(mode, SpeakTranscriptMode::Dictation),
            Self::Meetings => matches!(mode, SpeakTranscriptMode::Meeting),
            Self::Snippets => false,
        }
    }
}

/// Cached read-only state for the `OwO Speak` `Dictation` right-drawer tab.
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
    /// Active segmented filter tab (`All`, `Dictations`, `Meetings`, `Snippets`).
    pub(crate) filter_tab: SpeakFilterTab,
    /// Full read-only transcript detail fetched over `control.sock`.
    pub(crate) selected_detail: Option<SpeakTranscriptDetail>,
    /// Calm non-error message shown when `OwO Speak` is not running or a query failed.
    pub(crate) unavailable_message: Option<String>,
    /// Security refusal diagnostic shown when `lstat`, `0600`, or `getpeereid()` failed closed.
    pub(crate) security_error: Option<String>,
    /// Monotonic generation counter discarding stale background responses.
    pub(crate) generation: u64,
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
        self.generation = self.generation.wrapping_add(1);
    }

    /// Switches the active filter tab and exits any open transcript detail view.
    pub(crate) fn set_filter_tab(&mut self, tab: SpeakFilterTab) {
        self.filter_tab = tab;
        self.selected_detail = None;
    }

    /// Returns back to the transcript list view without dropping the loaded list.
    pub(crate) fn close_detail(&mut self) {
        self.selected_detail = None;
        self.unavailable_message = None;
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

/// Renders the read-only `OwO Speak` `Dictation` panel (or inline install card when `OwO Speak` is not installed).
pub(crate) fn render_transcripts_tab_content(
    state: &TranscriptsPanelState,
    addons: &AddonLifecycleState,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    if !addons.is_installed(OwOAddonId::Speak) {
        return render_speak_install_card(addons, colors, cx).into_any_element();
    }

    let status_text = if state.loading && !state.has_loaded_data() {
        "Querying OwO Speak…".to_string()
    } else if let Some(status) = &state.status {
        let enc_label = if status.encrypted {
            "Encrypted"
        } else {
            "Local"
        };
        if state.snippets.is_empty() {
            format!("{enc_label} · {} items", status.transcript_count)
        } else {
            format!(
                "{enc_label} · {} items · {} snippets",
                status.transcript_count,
                state.snippets.len()
            )
        }
    } else {
        "OwO Speak socket off".to_string()
    };

    let status_dot_color = if state.security_error.is_some() {
        colors.status_error
    } else if state.status.is_some() {
        colors.status_running
    } else {
        colors.text_muted
    };

    let header = div()
        .flex_shrink_0()
        .px_2p5()
        .py_2()
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .flex()
        .items_center()
        .gap_1p5()
        .child(
            div()
                .size(px(6.0))
                .rounded_full()
                .flex_shrink_0()
                .bg(rgb(status_dot_color)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_xs()
                .text_color(rgb(colors.text_secondary))
                .child(status_text),
        );

    let filter_strip = if state.selected_detail.is_none()
        && state.security_error.is_none()
        && state.status.is_some()
    {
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
    } else if state.status.is_none() && !state.loading {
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
        let filtered: Vec<&SpeakTranscriptSummary> = state
            .transcripts
            .iter()
            .filter(|item| state.filter_tab.matches_mode(item.mode))
            .collect();
        if filtered.is_empty() && !state.loading {
            let empty_copy = match state.filter_tab {
                SpeakFilterTab::Dictations => "No dictations recorded yet.",
                SpeakFilterTab::Meetings => "No meetings recorded yet.",
                SpeakFilterTab::All | SpeakFilterTab::Snippets => {
                    "Connected to OwO Speak · No dictations or meetings recorded yet."
                }
            };
            super::render_empty_state_panel(
                super::EmptyStatePanelSpec {
                    id: "speak-transcripts-empty-state",
                    heading: None,
                    body: gpui::SharedString::from(empty_copy),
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
                .child(render_transcript_list_view(&filtered, colors, cx))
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
        .child(header)
        .when_some(filter_strip, |el, strip| el.child(strip))
        .child(body)
        .into_any_element()
}

/// Renders the compact rounded-rectangle segmented filter strip (`All`, `Dictations`, `Meetings`, `Snippets`).
fn render_speak_filter_strip(
    state: &TranscriptsPanelState,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let total_count = state.transcripts.len();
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
        .flex_shrink_0()
        .px_2p5()
        .py_1p5()
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .flex()
        .flex_wrap()
        .items_center()
        .gap_1();

    for tab in SpeakFilterTab::ALL {
        let active = state.filter_tab == tab;
        let count = match tab {
            SpeakFilterTab::All => total_count,
            SpeakFilterTab::Dictations => dictations_count,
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
                .px_1p5()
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
                    rgb(colors.bg_surface_active)
                } else {
                    rgb(colors.bg_window)
                })
                .border_1()
                .border_color(if active {
                    rgb(crate::theme::contrasting_accent_ui(
                        colors,
                        colors.bg_surface_active,
                    ))
                } else {
                    rgb(colors.border_subtle)
                })
                .text_color(if active {
                    rgb(colors.text_primary)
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

/// Renders the scrollable list of decrypted `OwO Speak` dictation and meeting summaries.
fn render_transcript_list_view(
    transcripts: &[&SpeakTranscriptSummary],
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
        .gap_1p5();

    for (idx, item) in transcripts.iter().enumerate() {
        let title = format_speak_summary_title(item);
        let secondary_preview = item
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .and_then(|_| {
                item.preview
                    .as_deref()
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(str::to_string)
            });
        let duration = format_speak_duration(item.duration_ms);
        let seg_label = if item.segment_count == 1 {
            "1 seg".to_string()
        } else {
            format!("{} segs", item.segment_count)
        };
        let meta_line = match &item.app_name {
            Some(app) => format!("{duration} · {seg_label} · {app}"),
            None => format!("{duration} · {seg_label}"),
        };
        let transcript_id = item.id.clone();
        let mode_border = match item.mode {
            SpeakTranscriptMode::Meeting => {
                crate::theme::contrasting_accent_ui(colors, colors.bg_surface)
            }
            SpeakTranscriptMode::Dictation => colors.border_subtle,
        };
        let mode_text_color = match item.mode {
            SpeakTranscriptMode::Meeting => colors.text_primary,
            SpeakTranscriptMode::Dictation => colors.text_secondary,
        };

        list = list.child(
            div()
                .id(("speak-transcript-row", idx))
                .p_2()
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
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text_primary))
                                .child(title),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(colors.bg_window))
                                .border_1()
                                .border_color(rgb(mode_border))
                                .text_size(px(FILTER_CHIP_FONT_PX))
                                .text_color(rgb(mode_text_color))
                                .child(item.mode.label()),
                        ),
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
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(meta_line),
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
    use owo_mux_core::{SpeakTranscriptMode, SpeakTranscriptSummary};

    use super::{SpeakFilterTab, TranscriptsPanelState, format_speak_summary_title};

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
    fn speak_filter_tab_matches_modes_and_resets_detail_selection() {
        assert!(SpeakFilterTab::All.matches_mode(SpeakTranscriptMode::Dictation));
        assert!(SpeakFilterTab::All.matches_mode(SpeakTranscriptMode::Meeting));
        assert!(SpeakFilterTab::Dictations.matches_mode(SpeakTranscriptMode::Dictation));
        assert!(!SpeakFilterTab::Dictations.matches_mode(SpeakTranscriptMode::Meeting));
        assert!(SpeakFilterTab::Meetings.matches_mode(SpeakTranscriptMode::Meeting));
        assert!(!SpeakFilterTab::Meetings.matches_mode(SpeakTranscriptMode::Dictation));
        assert!(!SpeakFilterTab::Snippets.matches_mode(SpeakTranscriptMode::Dictation));

        let mut state = TranscriptsPanelState::default();
        assert!(!state.has_loaded_data());
        state.set_filter_tab(SpeakFilterTab::Snippets);
        assert_eq!(state.filter_tab, SpeakFilterTab::Snippets);
    }
}
