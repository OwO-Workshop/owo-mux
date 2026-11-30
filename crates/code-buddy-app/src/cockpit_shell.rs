use std::time::Duration;

use code_buddy_core::{
    CockpitRuntime, CoreError, DEFAULT_DISPATCH_HOST, Host, HostId, KeyModifiers, PanelSlot,
    SessionId, TerminalKeyInput, TerminalScroll, TerminalSize, TerminalSnapshot, TicketFilter,
    TicketId, TicketRecord, TicketsConfig,
};
use gpui::{
    Bounds, ClipboardItem, Context, FocusHandle, KeyDownEvent, MouseButton, ScrollDelta,
    ScrollWheelEvent, Task, Window, canvas, div, prelude::*, rgb,
};

use crate::gh_tickets::{GhTicketSource, load_tickets_config};
use crate::ghostty_backend::GhosttyTerminalBackend;
use crate::local_pty::LocalPtySessionBackend;
use crate::panels::{
    TicketsPanelState, render_buddies_sliver_panel, render_sidebar_panel, render_tickets_panel,
};
use crate::terminal_canvas::{
    TERMINAL_LINE_HEIGHT_PX, TERMINAL_PADDING_PX, compute_terminal_size_from_pixels,
    measure_cell_width, paint_terminal_snapshot,
};
use crate::theme;
use crate::worktree_dispatch::{
    build_dispatch_spawn_command, discover_git_repo_from_dir, prepare_worktree_for_host,
};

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
/// Scroll wheel multiplier translating discrete mouse wheel notches into viewport lines.
const SCROLL_LINES_MULTIPLIER: f32 = 3.0;
/// Maximum lines scrolled per wheel event to keep viewport updates bounded and overflow-safe.
const MAX_SCROLL_LINES_PER_EVENT: isize = 200;
/// Starting counter for numbered Session labels spawned after the initial Session.
const INITIAL_SESSION_LABEL_NUMBER: u64 = 2;

type LiveRuntime = CockpitRuntime<LocalPtySessionBackend, GhosttyTerminalBackend>;

/// Top-level GPUI 4-panel desktop shell for Code Buddy.
///
/// Hosts the four canonical Panel slots:
/// 1. Left Sidebar Panel (Hosts & Sessions)
/// 2. Top-Middle Animal Buddies placeholder sliver
/// 3. Center interactive raw Terminal Panel
/// 4. Collapsible Right Tickets placeholder Panel
pub struct CockpitShell {
    runtime: LiveRuntime,
    focus_handle: FocusHandle,
    cached_snapshot: Option<TerminalSnapshot>,
    snapshot_dirty: bool,
    scroll_pixel_remainder: f32,
    next_session_label_number: u64,
    last_error: Option<String>,
    tickets: TicketsPanelState,
    _poll_task: Task<()>,
}

impl CockpitShell {
    /// Initializes the 4-panel shell, spawns the first local PTY Session, and starts PTY polling.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial_size = TerminalSize::new_clamped(
            INITIAL_TERMINAL_COLS,
            INITIAL_TERMINAL_ROWS,
            INITIAL_CELL_WIDTH_PX,
            INITIAL_CELL_HEIGHT_PX,
        );
        let local_host = Host::local(HostId::new("mbp"), "MacBook Pro");
        let mut runtime = CockpitRuntime::new(
            local_host,
            LocalPtySessionBackend::new(),
            initial_size,
            GhosttyTerminalBackend::new,
        );

        let (tickets_config, config_error) = match load_tickets_config() {
            Ok(config) => (config, None),
            Err(err) => (TicketsConfig::default(), Some(err.to_string())),
        };
        runtime.register_host(Host::remote_ssh(
            HostId::new(DEFAULT_DISPATCH_HOST),
            "Mac Mini",
            DEFAULT_DISPATCH_HOST,
        ));
        if tickets_config.default_host.as_str() != "mbp" {
            let alias = tickets_config.default_host.as_str().to_string();
            runtime.register_host(Host::remote_ssh(
                tickets_config.default_host.clone(),
                alias.clone(),
                alias,
            ));
        }
        let initial_repo = std::env::current_dir()
            .ok()
            .and_then(|dir| dir.to_str().and_then(discover_git_repo_from_dir));
        let tickets = TicketsPanelState::new(tickets_config, initial_repo, config_error);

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
                let keep_running = this.update(cx, |shell, cx| match shell.runtime.pump_events() {
                    Ok(true) => {
                        shell.snapshot_dirty = true;
                        cx.notify();
                    }
                    Ok(false) => {}
                    Err(err) => {
                        shell.snapshot_dirty = true;
                        shell.last_error = Some(err.to_string());
                        cx.notify();
                    }
                });
                if keep_running.is_err() {
                    break;
                }
            }
        });

        let mut shell = Self {
            runtime,
            focus_handle,
            cached_snapshot: None,
            snapshot_dirty: true,
            scroll_pixel_remainder: 0.0,
            next_session_label_number: INITIAL_SESSION_LABEL_NUMBER,
            last_error,
            tickets,
            _poll_task: poll_task,
        };
        shell.refresh_tickets(cx);
        shell
    }

    pub(crate) fn spawn_new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let label_number = self.next_session_label_number;
        let title = format!("{} #{label_number}", default_shell_label());
        match self.runtime.spawn_local_session(title, None) {
            Ok(_) => {
                if let Some(next_number) = self.next_session_label_number.checked_add(1) {
                    self.next_session_label_number = next_number;
                }
                self.last_error = None;
                self.snapshot_dirty = true;
                self.scroll_pixel_remainder = 0.0;
                self.focus_handle.focus(window);
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    pub(crate) fn close_session_by_id(&mut self, session_id: SessionId, cx: &mut Context<Self>) {
        if let Err(err) = self.runtime.close_session(session_id) {
            self.last_error = Some(err.to_string());
        } else {
            self.last_error = None;
            self.snapshot_dirty = true;
            self.scroll_pixel_remainder = 0.0;
        }
        cx.notify();
    }

    pub(crate) fn focus_session_by_id(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = self.runtime.focus_session(session_id) {
            self.last_error = Some(err.to_string());
        } else {
            self.last_error = None;
            self.snapshot_dirty = true;
            self.scroll_pixel_remainder = 0.0;
            self.focus_handle.focus(window);
        }
        cx.notify();
    }

    pub(crate) fn toggle_tickets_panel(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self.runtime.toggle_panel(PanelSlot::Tickets) {
            self.last_error = Some(err.to_string());
        } else {
            self.last_error = None;
        }
        cx.notify();
    }

    pub(crate) fn set_ticket_filter(&mut self, filter: TicketFilter, cx: &mut Context<Self>) {
        self.tickets.filter = filter;
        cx.notify();
    }

    pub(crate) fn focus_ticket_by_id(
        &mut self,
        ticket_id: &TicketId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = self.runtime.focus_ticket_session(ticket_id) {
            self.tickets.status_error = Some(err.to_string());
        } else {
            self.tickets.status_error = None;
            self.last_error = None;
            self.snapshot_dirty = true;
            self.scroll_pixel_remainder = 0.0;
            self.focus_handle.focus(window);
        }
        cx.notify();
    }

    pub(crate) fn open_dispatch_launcher(&mut self, ticket: TicketRecord, cx: &mut Context<Self>) {
        self.discover_repos_from_sessions();
        self.tickets.open_dispatch_launcher(ticket);
        cx.notify();
    }

    pub(crate) fn cancel_ticket_dispatch(&mut self, cx: &mut Context<Self>) {
        self.tickets.dispatch_launcher = None;
        cx.notify();
    }

    pub(crate) fn select_dispatch_host(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        if let Some(launcher) = &mut self.tickets.dispatch_launcher {
            launcher.selected_host_id = host_id;
            launcher.error = None;
            cx.notify();
        }
    }

    pub(crate) fn select_dispatch_agent(&mut self, agent: String, cx: &mut Context<Self>) {
        if let Some(launcher) = &mut self.tickets.dispatch_launcher {
            launcher.selected_agent = agent;
            launcher.error = None;
            cx.notify();
        }
    }

    pub(crate) fn refresh_tickets(&mut self, cx: &mut Context<Self>) {
        self.discover_repos_from_sessions();
        let watched_repos = self.tickets.watched_repos();
        if watched_repos.is_empty() {
            self.tickets.loading = false;
            cx.notify();
            return;
        }

        self.tickets.loading = true;
        self.tickets.status_error = None;
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            let fetch_result = cx
                .background_executor()
                .spawn(async move {
                    let source = GhTicketSource::new();
                    let mut fetched = Vec::new();
                    let mut first_error: Option<String> = None;
                    for repo in &watched_repos {
                        match source.list_open_sync(repo) {
                            Ok(mut items) => fetched.append(&mut items),
                            Err(err) if first_error.is_none() => {
                                first_error = Some(err.to_string());
                            }
                            Err(_) => {}
                        }
                    }
                    (fetched, first_error)
                })
                .await;

            let _ = this.update(cx, |shell, cx| {
                let (fetched, error) = fetch_result;
                shell.tickets.records = fetched;
                shell.tickets.loading = false;
                shell.tickets.status_error = error;
                shell.sync_tickets_to_controller();
                cx.notify();
            });
        });

        self.tickets.refresh_task = Some(task);
    }

    pub(crate) fn confirm_ticket_dispatch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(launcher) = self.tickets.dispatch_launcher.as_mut() else {
            return;
        };
        if launcher.launching {
            return;
        }
        let plan = match launcher.preview_plan() {
            Ok(plan) => plan,
            Err(message) => {
                launcher.error = Some(message);
                cx.notify();
                return;
            }
        };
        let Some(host) = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .find(|candidate| candidate.id == plan.host_id)
            .cloned()
        else {
            launcher.error = Some(format!("Unknown Host `{}`", plan.host_id));
            cx.notify();
            return;
        };

        launcher.launching = true;
        launcher.error = None;
        self.focus_handle.focus(window);
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            let plan_for_bg = plan.clone();
            let host_for_bg = host.clone();
            let worktree_result = cx
                .background_executor()
                .spawn(async move { prepare_worktree_for_host(&plan_for_bg, &host_for_bg) })
                .await;

            let _ = this.update(cx, |shell, cx| match worktree_result {
                Ok(_) => {
                    let login_shell = LocalPtySessionBackend::default_login_shell();
                    let spawn_cmd = build_dispatch_spawn_command(&plan, &host, &login_shell);
                    match shell.runtime.spawn_session(
                        &plan.host_id,
                        plan.session_title.clone(),
                        spawn_cmd.program,
                        spawn_cmd.args,
                        spawn_cmd.working_directory,
                    ) {
                        Ok(session_id) => {
                            if let Err(err) = shell.runtime.link_session_to_ticket(
                                session_id,
                                plan.ticket_id.clone(),
                                Some(plan.buddy_note.clone()),
                            ) {
                                shell.tickets.status_error = Some(err.to_string());
                            }
                            shell.tickets.dispatch_launcher = None;
                            shell.sync_tickets_to_controller();
                            shell.last_error = None;
                            shell.snapshot_dirty = true;
                            shell.scroll_pixel_remainder = 0.0;

                            // Claim the GitHub Issue asynchronously without blocking the spawned Session.
                            let claim_repo = plan.repository.clone();
                            let claim_number = plan.issue_number;
                            cx.background_executor()
                                .spawn(async move {
                                    let _ =
                                        GhTicketSource::new().claim_sync(&claim_repo, claim_number);
                                })
                                .detach();
                        }
                        Err(err) => {
                            if let Some(active_launcher) = &mut shell.tickets.dispatch_launcher {
                                active_launcher.launching = false;
                                active_launcher.error = Some(err.to_string());
                            }
                        }
                    }
                    cx.notify();
                }
                Err(err) => {
                    if let Some(active_launcher) = &mut shell.tickets.dispatch_launcher {
                        active_launcher.launching = false;
                        active_launcher.error = Some(err.to_string());
                    }
                    cx.notify();
                }
            });
        });

        self.tickets.dispatch_task = Some(task);
    }

    fn discover_repos_from_sessions(&mut self) {
        let active_id = self.runtime.controller().active_session_id();
        let session_dirs: Vec<(bool, String)> = self
            .runtime
            .controller()
            .sessions()
            .iter()
            .filter_map(|session| {
                session
                    .working_directory
                    .as_ref()
                    .map(|dir| (Some(session.id) == active_id, dir.clone()))
            })
            .collect();
        for (is_active, dir) in session_dirs {
            if let Some((slug, root)) = discover_git_repo_from_dir(&dir) {
                self.tickets.record_discovered_repo(slug, root, is_active);
            }
        }
    }

    fn sync_tickets_to_controller(&mut self) {
        let grouped = self.tickets.grouped(self.runtime.controller());
        let domain_tickets = grouped
            .frontier
            .iter()
            .chain(grouped.active.iter())
            .chain(grouped.blocked.iter())
            .map(|item| {
                item.record
                    .to_domain_ticket(item.state, item.linked_session_id)
            })
            .collect();
        self.runtime.sync_tickets(domain_tickets);
    }

    fn resize_and_snapshot(
        &mut self,
        bounds: Bounds<gpui::Pixels>,
        cell_width_px: f32,
        cx: &mut Context<Self>,
    ) -> Option<TerminalSnapshot> {
        let previous_error = self.last_error.clone();
        let width_px = f32::from(bounds.size.width);
        let height_px = f32::from(bounds.size.height);

        // Guard against transient 0x0 or minimized bounds so live PTYs are never crushed to 1x1.
        let min_usable = TERMINAL_PADDING_PX * 2.0 + 1.0;
        if width_px >= min_usable && height_px >= min_usable {
            let target_size = compute_terminal_size_from_pixels(
                width_px,
                height_px,
                cell_width_px,
                TERMINAL_LINE_HEIGHT_PX,
            );
            if self.runtime.controller().sessions().is_empty() {
                // Keep cached snapshot empty when no Session is active.
                self.cached_snapshot = None;
                self.snapshot_dirty = false;
                return None;
            }
            match self.runtime.resize_viewport(target_size) {
                Ok(()) => {
                    if self.cached_snapshot.as_ref().is_none_or(|snap| {
                        snap.cols != target_size.cols() || snap.rows != target_size.rows()
                    }) {
                        self.snapshot_dirty = true;
                    }
                }
                Err(err) => {
                    self.last_error = Some(err.to_string());
                }
            }
        }

        if self.snapshot_dirty || self.cached_snapshot.is_none() {
            match self.runtime.active_snapshot() {
                Ok(snapshot) => {
                    self.cached_snapshot = snapshot;
                    self.snapshot_dirty = false;
                }
                Err(err) => {
                    self.last_error = Some(err.to_string());
                    self.cached_snapshot = None;
                }
            }
        }

        if self.last_error != previous_error {
            cx.notify();
        }
        self.cached_snapshot.clone()
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;

        if modifiers.platform {
            if self.handle_command_shortcut(
                keystroke.key.as_str(),
                modifiers.control,
                modifiers.alt,
                modifiers.shift,
                window,
                cx,
            ) {
                cx.stop_propagation();
            }
            return;
        }

        if self.tickets.has_open_dispatch_launcher() {
            match keystroke.key.as_str() {
                "enter" => {
                    self.confirm_ticket_dispatch(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "escape" => {
                    self.cancel_ticket_dispatch(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        let input = TerminalKeyInput {
            key: keystroke.key.clone(),
            key_char: keystroke.key_char.clone(),
            modifiers: KeyModifiers {
                control: modifiers.control,
                alt: modifiers.alt,
                shift: modifiers.shift,
                platform: modifiers.platform,
            },
        };

        match self.runtime.send_key_to_active(&input) {
            Ok(true) => {
                self.last_error = None;
                self.snapshot_dirty = true;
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
        control: bool,
        alt: bool,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // Never intercept Cmd+Ctrl+<key> combinations as cockpit shortcuts.
        if control {
            return false;
        }

        if alt && !shift {
            match key {
                "up" => {
                    if self.runtime.focus_previous_session().is_some() {
                        self.snapshot_dirty = true;
                        self.scroll_pixel_remainder = 0.0;
                        self.focus_handle.focus(window);
                        cx.notify();
                    }
                    return true;
                }
                "down" => {
                    if self.runtime.focus_next_session().is_some() {
                        self.snapshot_dirty = true;
                        self.scroll_pixel_remainder = 0.0;
                        self.focus_handle.focus(window);
                        cx.notify();
                    }
                    return true;
                }
                _ => {}
            }
        }

        if shift && !alt {
            if key.eq_ignore_ascii_case("u") {
                if self.runtime.focus_next_attention_session().is_some() {
                    self.snapshot_dirty = true;
                    self.scroll_pixel_remainder = 0.0;
                    self.focus_handle.focus(window);
                    cx.notify();
                }
                return true;
            }
            if key.eq_ignore_ascii_case("t") {
                self.toggle_tickets_panel(cx);
                return true;
            }
        }

        if !alt && !shift {
            if let Some(digit_index) = parse_one_based_digit(key) {
                match self.runtime.focus_session_by_number(digit_index) {
                    Ok(_) => {
                        self.last_error = None;
                        self.snapshot_dirty = true;
                        self.scroll_pixel_remainder = 0.0;
                        self.focus_handle.focus(window);
                        cx.notify();
                    }
                    Err(CoreError::SessionIndexOutOfRange { .. }) => {}
                    Err(err) => {
                        self.last_error = Some(err.to_string());
                        cx.notify();
                    }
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
                            self.last_error = None;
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
                    {
                        match self.runtime.send_paste_to_active(&text) {
                            Ok(_) => {
                                self.last_error = None;
                                self.snapshot_dirty = true;
                                cx.notify();
                            }
                            Err(err) => {
                                self.last_error = Some(err.to_string());
                                cx.notify();
                            }
                        }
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
            ScrollDelta::Lines(point) => {
                self.scroll_pixel_remainder = 0.0;
                if !point.y.is_finite() {
                    return;
                }
                (point.y * SCROLL_LINES_MULTIPLIER).round().clamp(
                    -(MAX_SCROLL_LINES_PER_EVENT as f32),
                    MAX_SCROLL_LINES_PER_EVENT as f32,
                ) as isize
            }
            ScrollDelta::Pixels(point) => {
                let delta_y = f32::from(point.y);
                if !delta_y.is_finite() {
                    return;
                }
                if (delta_y > 0.0 && self.scroll_pixel_remainder < 0.0)
                    || (delta_y < 0.0 && self.scroll_pixel_remainder > 0.0)
                {
                    self.scroll_pixel_remainder = 0.0;
                }
                let accumulated = self.scroll_pixel_remainder + delta_y;
                let whole_lines = (accumulated / TERMINAL_LINE_HEIGHT_PX).trunc();
                self.scroll_pixel_remainder = accumulated - (whole_lines * TERMINAL_LINE_HEIGHT_PX);
                whole_lines.clamp(
                    -(MAX_SCROLL_LINES_PER_EVENT as f32),
                    MAX_SCROLL_LINES_PER_EVENT as f32,
                ) as isize
            }
        };

        let Some(inverted_delta) = delta_lines.checked_neg() else {
            return;
        };
        if inverted_delta == 0 {
            return;
        }
        // Positive trackpad/wheel y scrolls up into scrollback, which Ghostty represents as negative delta.
        match self
            .runtime
            .scroll_active_viewport(TerminalScroll::Delta(inverted_delta))
        {
            Ok(()) => {
                self.last_error = None;
                self.snapshot_dirty = true;
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    fn render_terminal_panel(&self, is_focused: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let shell_entity = cx.entity().clone();
        let has_active_session = self.runtime.controller().active_session_id().is_some();

        let terminal_surface = canvas(
            move |bounds, window, cx| {
                let cell_width = measure_cell_width(window);
                let snapshot = shell_entity.update(cx, |shell, cx| {
                    shell.resize_and_snapshot(bounds, f32::from(cell_width), cx)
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
            .w_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(theme::BG_WINDOW))
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, window, cx| {
                    shell.focus_handle.focus(window);
                    cx.notify();
                }),
            )
            .on_scroll_wheel(cx.listener(|shell, event, _window, cx| {
                shell.handle_scroll_wheel(event, cx);
            }))
            .when_some(self.last_error.clone(), |el, error_msg| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .px_3()
                        .py_1()
                        .bg(rgb(theme::STATUS_ERROR))
                        .text_xs()
                        .text_color(rgb(theme::BG_WINDOW))
                        .child(error_msg),
                )
            })
            .child(if has_active_session {
                div().flex_1().w_full().min_h_0().child(terminal_surface)
            } else {
                div()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child("Press ⌘N to start a local interactive Terminal Session.")
            })
    }
}

impl Render for CockpitShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_focused = self.focus_handle.is_focused(window);
        let controller = self.runtime.controller();
        let tickets_visible = controller.is_panel_visible(PanelSlot::Tickets);

        div()
            .id("code-buddy-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .flex()
            .flex_row()
            .bg(rgb(theme::BG_WINDOW))
            .text_color(rgb(theme::TEXT_PRIMARY))
            .child(render_sidebar_panel(controller, cx))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(render_buddies_sliver_panel(controller, cx))
                    .child(self.render_terminal_panel(is_focused, cx)),
            )
            .when(tickets_visible, |el| {
                el.child(render_tickets_panel(controller, &self.tickets, cx))
            })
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
