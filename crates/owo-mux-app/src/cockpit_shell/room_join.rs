use std::collections::VecDeque;

use gpui::{AnyElement, Context, FontWeight, KeyDownEvent, MouseButton, Window, div, prelude::*, px, rgb, rgba};
use owo_mux_core::{OwoRoomJoinLink, ThemeColors, is_safe_openable_url, parse_owo_room_join_url};

use super::CockpitShell;

/// Maximum number of validated `owo://room/join` links buffered during cold launch before the shell window is ready.
pub const MAX_COLD_LAUNCH_OPEN_URLS: usize = 16;

/// Fail-closed cold-launch buffer for `Application::on_open_urls` deliveries before `CockpitShell` mounts.
///
/// Invalid URLs are rejected immediately without logging raw secrets. Once a live delivery sink
/// is attached, buffered links drain in FIFO order and subsequent deliveries forward immediately.
pub struct ColdLaunchUrlBuffer {
    buffered: VecDeque<OwoRoomJoinLink>,
    sink: Option<Box<dyn FnMut(OwoRoomJoinLink)>>,
}

impl Default for ColdLaunchUrlBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl ColdLaunchUrlBuffer {
    /// Creates an empty cold-launch URL buffer.
    #[must_use]
    pub fn new() -> Self {
        Self {
            buffered: VecDeque::new(),
            sink: None,
        }
    }

    /// Parses and enqueues incoming raw URLs from `Application::on_open_urls`, ignoring invalid links.
    ///
    /// Returns the number of valid `owo://room/join` links accepted.
    pub fn push_raw_urls<I, S>(&mut self, urls: I) -> usize
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut accepted = 0usize;
        for raw in urls {
            let Ok(link) = parse_owo_room_join_url(raw.as_ref()) else {
                continue;
            };
            accepted += 1;
            if let Some(sink) = self.sink.as_mut() {
                sink(link);
            } else {
                if self.buffered.len() >= MAX_COLD_LAUNCH_OPEN_URLS
                    && let Some(mut dropped) = self.buffered.pop_front()
                {
                    dropped.key.zeroize();
                }
                self.buffered.push_back(link);
            }
        }
        accepted
    }

    /// Returns the number of valid links currently buffered awaiting shell initialization.
    #[must_use]
    pub fn buffered_len(&self) -> usize {
        self.buffered.len()
    }

    /// Attaches the live UI delivery sink and drains all cold-launch buffered links in FIFO order.
    pub fn attach_sink<F>(&mut self, mut sink: F) -> usize
    where
        F: FnMut(OwoRoomJoinLink) + 'static,
    {
        let mut drained = 0usize;
        while let Some(link) = self.buffered.pop_front() {
            sink(link);
            drained += 1;
        }
        self.sink = Some(Box::new(sink));
        drained
    }
}

/// Modal state for the fail-closed Join Room confirmation sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRoomJoinState {
    /// Validated incoming `owo://room/join` link holding redacted/zeroizing `k`.
    pub link: OwoRoomJoinLink,
    /// Inline error message shown when `owo-roomd` is offline or join IPC fails.
    pub error_message: Option<String>,
    /// Optional safe HTTPS fallback URL (`https://<host>/room/<id>`, never containing `k`).
    pub browser_fallback_url: Option<String>,
}

impl PendingRoomJoinState {
    /// Creates a fresh pending confirmation state for a validated room join link.
    #[must_use]
    pub fn new(link: OwoRoomJoinLink) -> Self {
        Self {
            link,
            error_message: None,
            browser_fallback_url: None,
        }
    }

    /// Records an offline daemon error and exposes the safe browser fallback URL.
    pub fn set_offline_fallback(&mut self, message: String) {
        self.error_message = Some(message);
        self.browser_fallback_url = Some(self.link.browser_fallback_url());
    }

    /// Records a non-offline join error without exposing raw secret material.
    pub fn set_error(&mut self, message: String) {
        self.error_message = Some(message);
        self.browser_fallback_url = None;
    }

    /// Explicitly zeroizes the room secret before dropping this state.
    pub fn clear_and_zeroize(&mut self) {
        self.link.key.zeroize();
        self.error_message = None;
        self.browser_fallback_url = None;
    }
}

/// Error classification for local `owo-roomd` join IPC forwarding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomJoinIpcError {
    /// Neither `owod.sock` nor `~/Library/Application Support/owo/room/control.sock` is available.
    Offline(String),
    /// Socket failed `0600` permission, symlink, or `getpeereid()` peer verification (fail-closed).
    SecurityRejected(String),
    /// Connected daemon rejected or failed the `room.join` request.
    Failed(String),
}

impl RoomJoinIpcError {
    /// Returns the user-visible sanitized error message (guaranteed never to contain raw `k`).
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::Offline(msg) | Self::SecurityRejected(msg) | Self::Failed(msg) => msg,
        }
    }
}

/// Returns `true` when any full-window modal overlay (`command_palette` or `pending_room_join`) blocks terminal input and `Cmd+Shift+0`.
pub(super) const fn modal_overlay_blocks_input(
    command_palette_open: bool,
    pending_room_join_open: bool,
) -> bool {
    command_palette_open || pending_room_join_open
}

/// Returns `true` when a keystroke cancels the open Join Room confirmation sheet (plain `Escape`).
pub(super) fn is_room_join_cancel_key(key: &str, mods: owo_mux_core::KeyModifiers) -> bool {
    key == "escape" && !mods.platform && !mods.control && !mods.alt && !mods.shift
}

impl CockpitShell {
    /// Presents a validated `owo://room/join` link in the fail-closed confirmation sheet (never auto-connects).
    pub(crate) fn present_room_join_link(
        &mut self,
        link: OwoRoomJoinLink,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.prepare_for_full_window_modal(cx);
        self.command_palette = None;
        if let Some(mut previous) = self.pending_room_join.take() {
            previous.clear_and_zeroize();
        }
        self.pending_room_join = Some(PendingRoomJoinState::new(link));
        self.sync_modal_webview_occlusion();
        if let Some(window) = window {
            self.focus_handle.focus(window);
        }
        cx.notify();
    }

    /// Cancels the open Join Room confirmation sheet and explicitly zeroizes the room secret `k`.
    pub(crate) fn cancel_pending_room_join(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if let Some(mut pending) = self.pending_room_join.take() {
            pending.clear_and_zeroize();
            self.sync_modal_webview_occlusion();
            if let Some(window) = window {
                self.focus_center_terminal(window, cx);
            }
            cx.notify();
        }
    }

    /// Opens the safe HTTPS browser fallback URL (`https://<host>/room/<id>`, no secret `k`) when `owo-roomd` is offline.
    pub(super) fn open_pending_room_in_browser(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self
            .pending_room_join
            .as_ref()
            .and_then(|pending| pending.browser_fallback_url.clone())
        else {
            return;
        };
        if is_safe_openable_url(&url) {
            cx.open_url(&url);
        }
    }

    /// Consumes all key events while the Join Room confirmation sheet is open, cancelling and zeroizing `k` on `Esc`.
    pub(super) fn handle_room_join_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if is_room_join_cancel_key(
            event.keystroke.key.as_str(),
            super::to_key_modifiers(event.keystroke.modifiers),
        ) {
            self.cancel_pending_room_join(Some(window), cx);
        }
    }
}

/// Renders the fail-closed Join Room confirmation modal sheet displaying `host`, `id`, and redacted `k`.
pub(super) fn render_room_join_sheet(
    state: &PendingRoomJoinState,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> AnyElement {
    let host = state.link.host.clone();
    let room_id = state.link.room_id.clone();
    let redacted_key = state.link.key.redacted_preview();
    let error_message = state.error_message.clone();
    let has_browser_fallback = state.browser_fallback_url.is_some();

    div()
        .id("room-join-modal-scrim")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(0x0000_0099))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.cancel_pending_room_join(Some(window), cx);
            }),
        )
        .child(
            div()
                .id("room-join-modal-card")
                .w(px(460.0))
                .max_w(px(520.0))
                .p(px(20.0))
                .rounded(px(10.0))
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| {
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child("Join OwO Room?"),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(colors.text_muted))
                        .child("Verify the room details below before connecting. OwO Mux never joins rooms automatically."),
                )
                .child(
                    div()
                        .p(px(12.0))
                        .rounded(px(6.0))
                        .bg(rgb(colors.bg_window))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(render_room_join_field("Host", &host, colors))
                        .child(render_room_join_field("Room ID", &room_id, colors))
                        .child(render_room_join_field("Secret", &redacted_key, colors)),
                )
                .when_some(error_message, |el, message| {
                    el.child(
                        div()
                            .id("room-join-error-banner")
                            .p(px(10.0))
                            .rounded(px(6.0))
                            .bg(rgb(colors.bg_surface_active))
                            .border_1()
                            .border_color(rgb(colors.status_error))
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(rgb(colors.status_error))
                                    .child(message),
                            )
                            .when(has_browser_fallback, |banner| {
                                banner.child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .child(
                                            div()
                                                .id("room-join-open-browser-btn")
                                                .cursor_pointer()
                                                .px(px(10.0))
                                                .py(px(4.0))
                                                .rounded(px(5.0))
                                                .bg(rgb(colors.bg_surface))
                                                .border_1()
                                                .border_color(rgb(colors.border_subtle))
                                                .text_size(px(12.0))
                                                .text_color(rgb(
                                                    crate::theme::contrasting_accent_fg(
                                                        colors,
                                                        colors.bg_surface,
                                                    ),
                                                ))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|shell, _, _, cx| {
                                                        cx.stop_propagation();
                                                        shell.open_pending_room_in_browser(cx);
                                                    }),
                                                )
                                                .child("Open in Browser"),
                                        ),
                                )
                            }),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_end()
                        .gap(px(8.0))
                        .pt(px(4.0))
                        .child(
                            div()
                                .id("room-join-cancel-btn")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(rgb(colors.bg_surface_active))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .text_size(px(12.0))
                                .text_color(rgb(colors.text_primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, window, cx| {
                                        cx.stop_propagation();
                                        shell.cancel_pending_room_join(Some(window), cx);
                                    }),
                                )
                                .child("Cancel (Esc)"),
                        )
                        .child(
                            div()
                                .id("room-join-confirm-btn")
                                .cursor_pointer()
                                .px(px(14.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(rgb(colors.accent_primary))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(crate::theme::contrasting_foreground_for_bg(
                                    colors.accent_primary,
                                )))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, window, cx| {
                                        cx.stop_propagation();
                                        shell.confirm_pending_room_join(Some(window), cx);
                                    }),
                                )
                                .child("Join Room"),
                        ),
                ),
        )
        .into_any_element()
}

/// Renders a single label/value row inside the Join Room confirmation card.
fn render_room_join_field(label: &str, value: &str, colors: ThemeColors) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .text_size(px(11.0))
                .text_color(rgb(colors.text_muted))
                .child(label.to_string()),
        )
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.text_primary))
                .child(value.to_string()),
        )
        .into_any_element()
}
