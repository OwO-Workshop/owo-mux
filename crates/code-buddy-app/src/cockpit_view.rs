use std::time::Duration;

use code_buddy_core::{
    CockpitRuntime, CoreError, Host, HostId, KeyModifiers, PanelSlot, SessionId, SessionStatus,
    TerminalKeyInput, TerminalScroll, TerminalSize, TerminalSnapshot,
};
use gpui::{
    Bounds, ClipboardItem, Context, FocusHandle, KeyDownEvent, MouseButton, ScrollDelta,
    ScrollWheelEvent, SharedString, Task, Window, canvas, div, prelude::*, px, rgb,
};

use crate::ghostty_backend::GhosttyTerminalBackend;
use crate::local_pty::LocalPtySessionBackend;
use crate::terminal_canvas::{
    TERMINAL_LINE_HEIGHT_PX, compute_terminal_size_from_pixels, measure_cell_width,
    paint_terminal_snapshot,
};
use crate::theme;

/// Poll interval for draining live PTY output into the GPUI Metal surface (~60 Hz).
const PTY_POLL_INTERVAL: Duration = Duration::from_millis(16);
/// Initial terminal grid columns before the first GPUI layout measurement arrives.
const INITIAL_TERMINAL_COLS: u16 = 100;
/// Initial terminal grid rows before the first GPUI layout measurement arrives.
const INITIAL_TERMINAL_ROWS: u16 = 32;
/// Initial fallback cell width in pixels before CoreText measures the font.
const INITIAL_CELL_WIDTH_PX: u32 = 8;
/// Initial fallback cell height in pixels before CoreText measures the font.
const INITIAL_CELL_HEIGHT_PX: u32 = 19;
/// Scroll wheel multiplier when translating mouse/trackpad lines into viewport rows.
const SCROLL_LINES_MULTIPLIER: f32 = 3.0;

type LiveRuntime = CockpitRuntime<
    LocalPtySessionBackend,
    GhosttyTerminalBackend,
    fn(TerminalSize) -> Result<GhosttyTerminalBackend, CoreError>,
>;

/// Top-level GPUI 4-panel desktop shell for Code Buddy.
///
/// Hosts the four canonical Panel slots:
/// 1. Left Sidebar Panel (Hosts & Sessions)
/// 2. Top-Middle Animal Buddies placeholder sliver
/// 3. Center interactive raw Terminal Panel
/// 4. Collapsible Right Tickets placeholder Panel
pub struct CockpitView {
    runtime: LiveRuntime,
    focus_handle: FocusHandle,
    last_error: Option<String>,
    _poll_task: Task<()>,
}

impl CockpitView {
    /// Initializes the 4-panel shell, spawns the first local PTY Session, and starts PTY polling.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial_size = TerminalSize {
            cols: INITIAL_TERMINAL_COLS,
            rows: INITIAL_TERMINAL_ROWS,
            cell_width_px: INITIAL_CELL_WIDTH_PX,
            cell_height_px: INITIAL_CELL_HEIGHT_PX,
        };
        let local_host = Host::local(HostId::new("mbp"), "MacBook Pro");
        let mut runtime = CockpitRuntime::new(
            local_host,
            LocalPtySessionBackend::new(),
            initial_size,
            GhosttyTerminalBackend::new
                as fn(TerminalSize) -> Result<GhosttyTerminalBackend, CoreError>,
        );

        let initial_title = default_shell_label();
        let last_error = runtime
            .spawn_local_session(initial_title, None)
            .err()
            .map(|err| err.to_string());

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);

        let poll_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PTY_POLL_INTERVAL).await;
                let keep_running = this.update(cx, |view, cx| match view.runtime.pump_events() {
                    Ok(true) => cx.notify(),
                    Ok(false) => {}
                    Err(err) => {
                        view.last_error = Some(err.to_string());
                        cx.notify();
                    }
                });
                if keep_running.is_err() {
                    break;
                }
            }
        });

        Self {
            runtime,
            focus_handle,
            last_error,
            _poll_task: poll_task,
        }
    }

    fn spawn_new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next_number = self.runtime.controller().sessions().len() + 1;
        let title = format!("{} #{next_number}", default_shell_label());
        match self.runtime.spawn_local_session(title, None) {
            Ok(_) => {
                self.last_error = None;
                self.focus_handle.focus(window);
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    fn close_session_by_id(&mut self, session_id: SessionId, cx: &mut Context<Self>) {
        if let Err(err) = self.runtime.close_session(session_id) {
            self.last_error = Some(err.to_string());
        } else {
            self.last_error = None;
        }
        cx.notify();
    }

    fn focus_session_by_id(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = self.runtime.controller_mut().focus_session(session_id) {
            self.last_error = Some(err.to_string());
        } else {
            self.last_error = None;
            self.focus_handle.focus(window);
        }
        cx.notify();
    }

    fn toggle_tickets_panel(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self
            .runtime
            .controller_mut()
            .toggle_panel(PanelSlot::Tickets)
        {
            self.last_error = Some(err.to_string());
        }
        cx.notify();
    }

    fn resize_and_snapshot(
        &mut self,
        bounds: Bounds<gpui::Pixels>,
        cell_width_px: f32,
    ) -> Option<TerminalSnapshot> {
        let target_size = compute_terminal_size_from_pixels(
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
            cell_width_px,
            TERMINAL_LINE_HEIGHT_PX,
        );
        if let Err(err) = self.runtime.resize_viewport(target_size) {
            self.last_error = Some(err.to_string());
        }
        match self.runtime.active_snapshot() {
            Ok(snapshot) => snapshot,
            Err(err) => {
                self.last_error = Some(err.to_string());
                None
            }
        }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let mods = ks.modifiers;

        if mods.platform {
            if self.handle_command_shortcut(ks.key.as_str(), mods.alt, mods.shift, window, cx) {
                cx.stop_propagation();
            }
            return;
        }

        let input = TerminalKeyInput {
            key: ks.key.clone(),
            key_char: ks.key_char.clone(),
            modifiers: KeyModifiers {
                control: mods.control,
                alt: mods.alt,
                shift: mods.shift,
                platform: mods.platform,
            },
        };

        match self.runtime.send_key_to_active(&input) {
            Ok(true) => {
                self.last_error = None;
                cx.stop_propagation();
            }
            Ok(false) => {}
            Err(err) => {
                self.last_error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    fn handle_command_shortcut(
        &mut self,
        key: &str,
        alt: bool,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if alt && !shift {
            match key {
                "up" => {
                    if self
                        .runtime
                        .controller_mut()
                        .focus_previous_session()
                        .is_some()
                    {
                        self.focus_handle.focus(window);
                        cx.notify();
                    }
                    return true;
                }
                "down" => {
                    if self.runtime.controller_mut().focus_next_session().is_some() {
                        self.focus_handle.focus(window);
                        cx.notify();
                    }
                    return true;
                }
                _ => {}
            }
        }

        if shift && !alt && key.eq_ignore_ascii_case("u") {
            if self
                .runtime
                .controller_mut()
                .focus_next_attention_session()
                .is_some()
            {
                self.focus_handle.focus(window);
                cx.notify();
            }
            return true;
        }

        if !alt && !shift {
            if let Some(digit_index) = parse_one_based_digit(key) {
                if self
                    .runtime
                    .controller_mut()
                    .focus_session_by_number(digit_index)
                    .is_ok()
                {
                    self.focus_handle.focus(window);
                    cx.notify();
                }
                return true;
            }

            match key {
                "n" => {
                    self.spawn_new_session(window, cx);
                    return true;
                }
                "w" => {
                    if let Some(active_id) = self.runtime.controller().active_session_id() {
                        self.close_session_by_id(active_id, cx);
                    }
                    return true;
                }
                "b" => {
                    self.toggle_tickets_panel(cx);
                    return true;
                }
                "c" => {
                    match self.runtime.active_visible_text() {
                        Ok(Some(text)) if !text.is_empty() => {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                        Ok(_) => {}
                        Err(err) => {
                            self.last_error = Some(err.to_string());
                            cx.notify();
                        }
                    }
                    return true;
                }
                "v" => {
                    if let Some(item) = cx.read_from_clipboard()
                        && let Some(text) = item.text()
                        && let Err(err) = self.runtime.send_paste_to_active(&text)
                    {
                        self.last_error = Some(err.to_string());
                        cx.notify();
                    }
                    return true;
                }
                _ => {}
            }
        }

        false
    }

    fn handle_scroll_wheel(&mut self, event: &ScrollWheelEvent, cx: &mut Context<Self>) {
        let delta_lines = match event.delta {
            ScrollDelta::Lines(point) => (point.y * SCROLL_LINES_MULTIPLIER).round() as isize,
            ScrollDelta::Pixels(point) => {
                (f32::from(point.y) / TERMINAL_LINE_HEIGHT_PX).round() as isize
            }
        };
        if delta_lines == 0 {
            return;
        }
        // Positive trackpad/wheel y scrolls up into scrollback, which Ghostty represents as negative delta.
        if let Err(err) = self
            .runtime
            .scroll_active_viewport(TerminalScroll::Delta(-delta_lines))
        {
            self.last_error = Some(err.to_string());
        }
        cx.notify();
    }

    fn render_sidebar_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let controller = self.runtime.controller();
        let active_id = controller.active_session_id();
        let sessions = controller.sessions();
        let unread_count = controller.unread_attention_count();

        let mut session_list = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .flex_1()
            .overflow_hidden();

        for (index, session) in sessions.iter().enumerate() {
            let is_active = active_id == Some(session.id);
            let session_id = session.id;
            let shortcut_hint = if index < 9 {
                format!("⌘{}", index + 1)
            } else {
                String::new()
            };

            let row = div()
                .id(SharedString::from(format!(
                    "sidebar-session-{}",
                    session_id.raw()
                )))
                .flex()
                .items_center()
                .justify_between()
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .cursor_pointer()
                .border_1()
                .border_color(if is_active {
                    rgb(theme::BORDER_ACCENT)
                } else {
                    rgb(theme::BG_PANEL)
                })
                .bg(if is_active {
                    rgb(theme::BG_SURFACE_ACTIVE)
                } else {
                    rgb(theme::BG_PANEL)
                })
                .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, window, cx| {
                        view.focus_session_by_id(session_id, window, cx);
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .size(px(8.0))
                                .rounded_full()
                                .bg(rgb(status_color(session.status))),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(theme::TEXT_PRIMARY))
                                .truncate()
                                .child(session.title.clone()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child(shortcut_hint),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "close-session-{}",
                                    session_id.raw()
                                )))
                                .px_1()
                                .rounded_sm()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_MUTED))
                                .hover(|style| {
                                    style
                                        .bg(rgb(theme::BG_SURFACE))
                                        .text_color(rgb(theme::TEXT_PRIMARY))
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, _window, cx| {
                                        cx.stop_propagation();
                                        view.close_session_by_id(session_id, cx);
                                    }),
                                )
                                .child("×"),
                        ),
                );

            session_list = session_list.child(row);
        }

        if sessions.is_empty() {
            session_list = session_list.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(theme::BG_SURFACE))
                    .text_xs()
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child("No active Sessions. Press ⌘N or click + New."),
            );
        }

        div()
            .w(px(theme::SIDEBAR_WIDTH_PX))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(theme::BG_PANEL))
            .border_r_1()
            .border_color(rgb(theme::BORDER_SUBTLE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .h(px(theme::BUDDIES_SLIVER_HEIGHT_PX))
                    .border_b_1()
                    .border_color(rgb(theme::BORDER_SUBTLE))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child("Code Buddy"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child("Host: mbp (local)"),
                            ),
                    )
                    .child(
                        div()
                            .id("new-session-button")
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(theme::ACCENT_PRIMARY))
                            .hover(|style| style.bg(rgb(theme::ACCENT_PRIMARY_HOVER)))
                            .cursor_pointer()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, _, window, cx| {
                                    view.spawn_new_session(window, cx);
                                }),
                            )
                            .child("+ New"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child(format!("SESSIONS ({})", sessions.len())),
                    )
                    .when(unread_count > 0, |el| {
                        el.child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_full()
                                .bg(rgb(theme::STATUS_ATTENTION))
                                .text_xs()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(theme::BG_WINDOW))
                                .child(format!("{unread_count}")),
                        )
                    }),
            )
            .child(session_list)
            .child(
                div()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(rgb(theme::BORDER_SUBTLE))
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("⌘1..9 • ⌘⌥↑↓ • ⌘N new • ⌘B tickets"),
            )
    }

    fn render_buddies_sliver_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let controller = self.runtime.controller();
        let active_id = controller.active_session_id();
        let tickets_visible = controller.is_panel_visible(PanelSlot::Tickets);

        let mut buddy_strip = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_1()
            .overflow_hidden();

        for session in controller.sessions() {
            let session_id = session.id;
            let is_active = active_id == Some(session_id);
            let buddy_label = controller
                .buddy_for_session(session_id)
                .map_or("Buddy", |buddy| buddy.species.label());

            buddy_strip = buddy_strip.child(
                div()
                    .id(SharedString::from(format!(
                        "buddy-pill-{}",
                        session_id.raw()
                    )))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if is_active {
                        rgb(theme::BORDER_ACCENT)
                    } else {
                        rgb(theme::BORDER_SUBTLE)
                    })
                    .bg(if is_active {
                        rgb(theme::BG_SURFACE_ACTIVE)
                    } else {
                        rgb(theme::BG_SURFACE)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            view.focus_session_by_id(session_id, window, cx);
                        }),
                    )
                    .child(
                        div()
                            .size(px(7.0))
                            .rounded_full()
                            .bg(rgb(status_color(session.status))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(buddy_label),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child(session.title.clone()),
                    ),
            );
        }

        if controller.sessions().is_empty() {
            buddy_strip = buddy_strip.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Animal Buddies Sliver — spawn a Session to meet your Buddy"),
            );
        }

        div()
            .h(px(theme::BUDDIES_SLIVER_HEIGHT_PX))
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_3()
            .bg(rgb(theme::BG_PANEL))
            .border_b_1()
            .border_color(rgb(theme::BORDER_SUBTLE))
            .child(buddy_strip)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(theme::BG_SURFACE))
                            .border_1()
                            .border_color(rgb(theme::BORDER_SUBTLE))
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Keep Alive: Off"),
                    )
                    .child(
                        div()
                            .id("toggle-tickets-panel")
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(if tickets_visible {
                                rgb(theme::BG_SURFACE_ACTIVE)
                            } else {
                                rgb(theme::BG_SURFACE)
                            })
                            .border_1()
                            .border_color(rgb(theme::BORDER_SUBTLE))
                            .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
                            .text_xs()
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, _, _window, cx| {
                                    view.toggle_tickets_panel(cx);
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

    fn render_terminal_panel(&self, is_focused: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let view_entity = cx.entity().clone();
        let has_active_session = self.runtime.controller().active_session_id().is_some();

        let terminal_surface = canvas(
            move |bounds, window, cx| {
                let cell_width = measure_cell_width(window);
                let snapshot = view_entity.update(cx, |view, _| {
                    view.resize_and_snapshot(bounds, f32::from(cell_width))
                });
                (cell_width, snapshot)
            },
            move |bounds, (cell_width, snapshot), window, cx| {
                if let Some(snapshot) = snapshot {
                    paint_terminal_snapshot(bounds, &snapshot, cell_width, is_focused, window, cx);
                }
            },
        )
        .size_full();

        div()
            .id("center-terminal-panel")
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(theme::BG_WINDOW))
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    view.focus_handle.focus(window);
                    cx.notify();
                }),
            )
            .on_scroll_wheel(cx.listener(|view, event, _window, cx| {
                view.handle_scroll_wheel(event, cx);
            }))
            .when_some(self.last_error.clone(), |el, error_msg| {
                el.child(
                    div()
                        .px_3()
                        .py_1()
                        .bg(rgb(theme::STATUS_ERROR))
                        .text_xs()
                        .text_color(rgb(theme::BG_WINDOW))
                        .child(error_msg),
                )
            })
            .child(if has_active_session {
                div().flex_1().size_full().child(terminal_surface)
            } else {
                div()
                    .flex_1()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child("Press ⌘N to start a local interactive Terminal Session.")
            })
    }

    fn render_tickets_panel(&self) -> impl IntoElement {
        div()
            .w(px(theme::TICKETS_PANEL_WIDTH_PX))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(theme::BG_PANEL))
            .border_l_1()
            .border_color(rgb(theme::BORDER_SUBTLE))
            .child(
                div()
                    .h(px(theme::BUDDIES_SLIVER_HEIGHT_PX))
                    .px_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(rgb(theme::BORDER_SUBTLE))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child("Tickets"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("⌘B to collapse"),
                    ),
            )
            .child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .p_3()
                            .rounded_md()
                            .bg(rgb(theme::BG_SURFACE))
                            .border_1()
                            .border_color(rgb(theme::BORDER_SUBTLE))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child("Tickets Panel Slot Ready"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child(
                                        "GitHub Issues Frontier / Active / Blocked queue and 1-click worktree Dispatch connect here via TicketSource.",
                                    ),
                            ),
                    ),
            )
    }
}

impl Render for CockpitView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_focused = self.focus_handle.is_focused(window);
        let tickets_visible = self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::Tickets);

        div()
            .id("code-buddy-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .flex()
            .flex_row()
            .bg(rgb(theme::BG_WINDOW))
            .text_color(rgb(theme::TEXT_PRIMARY))
            .child(self.render_sidebar_panel(cx))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(self.render_buddies_sliver_panel(cx))
                    .child(self.render_terminal_panel(is_focused, cx)),
            )
            .when(tickets_visible, |el| el.child(self.render_tickets_panel()))
    }
}

fn default_shell_label() -> String {
    let shell_path = LocalPtySessionBackend::default_login_shell();
    shell_path
        .rsplit('/')
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or("shell")
        .to_string()
}

fn parse_one_based_digit(key: &str) -> Option<usize> {
    match key {
        "1" => Some(1),
        "2" => Some(2),
        "3" => Some(3),
        "4" => Some(4),
        "5" => Some(5),
        "6" => Some(6),
        "7" => Some(7),
        "8" => Some(8),
        "9" => Some(9),
        _ => None,
    }
}

const fn status_color(status: SessionStatus) -> u32 {
    match status {
        SessionStatus::Running => theme::STATUS_RUNNING,
        SessionStatus::NeedsAttention => theme::STATUS_ATTENTION,
        SessionStatus::Stopped => theme::STATUS_STOPPED,
        SessionStatus::Error => theme::STATUS_ERROR,
    }
}
