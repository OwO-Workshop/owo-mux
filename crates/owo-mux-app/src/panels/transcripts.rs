use gpui::{Context, FontWeight, MouseButton, div, prelude::*, px, rgb};
use owo_mux_core::{
    SpeakSpeaker, SpeakStatus, SpeakTranscriptDetail, SpeakTranscriptSummary, ThemeColors,
    format_speak_duration, format_speak_timestamp_ms,
};

use crate::cockpit_shell::CockpitShell;
use crate::panels::simple_tooltip_builder;

/// Upper cap on transcript utterance rows rendered in one GPUI pass to preserve 120 Hz frame budgets.
const MAX_RENDERED_TRANSCRIPT_SEGMENTS: usize = 400;

/// Cached read-only state for the opt-in `OwO Speak` `Transcripts` right-drawer tab.
#[derive(Debug, Clone, Default)]
pub(crate) struct TranscriptsPanelState {
    /// True while an E-core `control.sock` fetch is in flight.
    pub(crate) loading: bool,
    /// Last verified `OwO Speak` status response, or `None` when not connected.
    pub(crate) status: Option<SpeakStatus>,
    /// Bounded list of decrypted transcript summaries received over `control.sock`.
    pub(crate) transcripts: Vec<SpeakTranscriptSummary>,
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
    /// Clears all cached decrypted transcript text from memory (called when disabling the tab).
    pub(crate) fn clear(&mut self) {
        self.loading = false;
        self.status = None;
        self.transcripts.clear();
        self.selected_detail = None;
        self.unavailable_message = None;
        self.security_error = None;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Returns back to the transcript list view without dropping the loaded list.
    pub(crate) fn close_detail(&mut self) {
        self.selected_detail = None;
        self.unavailable_message = None;
    }
}

/// Renders the opt-in read-only `OwO Speak` `Transcripts` tab inside the unified Right Drawer.
pub(crate) fn render_transcripts_tab_content(
    state: &TranscriptsPanelState,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let status_text = if state.loading {
        "Querying OwO Speak…".to_string()
    } else if let Some(status) = &state.status {
        let enc_label = if status.encrypted {
            "Encrypted"
        } else {
            "Local"
        };
        format!("{enc_label} · {} transcripts", status.transcript_count)
    } else {
        "OwO Speak not running".to_string()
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
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .min_w_0()
                .child(
                    div()
                        .size(px(6.0))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(rgb(status_dot_color)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .truncate()
                        .child(status_text),
                ),
        )
        .child(
            div()
                .id("transcripts-refresh-button")
                .flex_shrink_0()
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
                    "Refresh encrypted transcripts over OwO Speak 0600 AF_UNIX control.sock",
                    colors,
                ))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, _window, cx| {
                        cx.stop_propagation();
                        shell.refresh_speak_transcripts(cx);
                    }),
                )
                .child("Refresh"),
        );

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
            .unwrap_or_else(|| "OwO Speak not running / bridge disabled.".to_string());
        div()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(colors.text_primary))
                            .child("OwO Speak not running / bridge disabled"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(colors.text_secondary))
                            .child(message),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(colors.text_muted))
                            .child("OwO Mux never reads plaintext transcript files off disk. Start OwO Speak and enable \"Allow OwO Mux Local Query Socket (control.sock)\" to query encrypted .owoe transcripts over 0600 AF_UNIX IPC."),
                    ),
            )
            .into_any_element()
    } else if state.transcripts.is_empty() && !state.loading {
        div()
            .p_3()
            .child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child("Connected to OwO Speak · No encrypted transcripts recorded yet."),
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
            .child(render_transcript_list_view(&state.transcripts, colors, cx))
            .into_any_element()
    };

    div()
        .id("transcripts-tab-panel")
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .child(header)
        .child(body)
}

/// Renders the scrollable list of decrypted `OwO Speak` transcript summaries.
fn render_transcript_list_view(
    transcripts: &[SpeakTranscriptSummary],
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
        let title = item.title.clone().unwrap_or_else(|| item.id.clone());
        let duration = format_speak_duration(item.duration_ms);
        let meta_line = match &item.app_name {
            Some(app) => format!(
                "{} · {} · {} segs · {app}",
                item.mode.label(),
                duration,
                item.segment_count
            ),
            None => format!(
                "{} · {} · {} segs",
                item.mode.label(),
                duration,
                item.segment_count
            ),
        };
        let transcript_id = item.id.clone();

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
                .gap_0p5()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .truncate()
                        .child(title),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .truncate()
                        .child(meta_line),
                ),
        );
    }

    list
}

/// Renders the bounded read-only viewer for a single fetched `OwO Speak` transcript with `Copy Snippet`.
fn render_transcript_detail_view(
    detail: &SpeakTranscriptDetail,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let heading = detail.title.clone().unwrap_or_else(|| detail.id.clone());
    let snippet_text = if detail.markdown.trim().is_empty() {
        detail.clean_text.clone()
    } else {
        detail.markdown.clone()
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

    if detail.segments.is_empty() {
        content = content.child(
            div()
                .p_2()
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
                SpeakSpeaker::Me => colors.accent_primary,
                SpeakSpeaker::Others => colors.border_accent,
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
                        "Showing first {MAX_RENDERED_TRANSCRIPT_SEGMENTS} of {} segments · Use Copy Snippet for full text.",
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
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .truncate()
                        .child(heading),
                )
                .child(
                    div()
                        .id("transcript-detail-copy-snippet")
                        .flex_shrink_0()
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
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
                            "Copy timestamped Me / Others transcript snippet to clipboard",
                            colors,
                        ))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.copy_speak_transcript_snippet(snippet_text.clone(), cx);
                            }),
                        )
                        .child("Copy Snippet"),
                ),
        )
        .child(content)
}
