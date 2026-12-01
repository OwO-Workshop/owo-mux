use std::time::{Duration, Instant};

use code_buddy_core::{
    CockpitRuntime, CodeBuddyConfig, CoreError, Host, HostId, KeepAliveController, KeyModifiers,
    PanelSlot, SessionId, TerminalKeyInput, TerminalScroll, TerminalSize, TerminalSnapshot,
};
use gpui::{
    Bounds, ClipboardItem, Context, FocusHandle, KeyDownEvent, MouseButton, Pixels, ScrollDelta,
    ScrollWheelEvent, Subscription, Task, Window, canvas, div, prelude::*, px, rgb,
};

use crate::JumpNextAttention;
use crate::ghostty_backend::GhosttyTerminalBackend;
use crate::local_pty::LocalPtySessionBackend;
use crate::macos_power::MacOsPowerAssertion;
use crate::panels::{
    ArtifactPanelHost, render_artifact_panel, render_buddies_sliver_panel,
    render_keep_alive_popover, render_sidebar_panel, render_tickets_panel,
};
use crate::remote_tmux::{MultiHostSessionBackend, RemoteTmuxSessionBackend};
use crate::terminal_canvas::{
    TERMINAL_LINE_HEIGHT_PX, TERMINAL_PADDING_PX, compute_terminal_size_from_pixels,
    measure_cell_width, paint_terminal_snapshot,
};
use crate::theme;

/// Poll interval for draining live PTY output into the GPUI Metal surface (~60 Hz).
const PTY_POLL_INTERVAL: Duration = Duration::from_millis(16);
/// Number of 16 ms PTY poll ticks between live AC/battery and external-display probes (~2 seconds).
const POWER_ENV_POLL_INTERVAL_TICKS: u32 = 125;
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
/// Height of the compact bottom Artifact Panel launcher strip in logical pixels.
const ARTIFACT_BAR_HEIGHT_PX: f32 = 28.0;
/// Background polling interval for checking local HTML / Rust → WASM hot-reload changes off the UI thread.
const ARTIFACT_HOT_RELOAD_INTERVAL: Duration = Duration::from_millis(350);

type LiveRuntime = CockpitRuntime<MultiHostSessionBackend, GhosttyTerminalBackend>;

/// Top-level GPUI 4-panel desktop shell for Code Buddy.
///
/// Hosts the four canonical Panel slots:
/// 1. Left Sidebar Panel (Hosts & Sessions)
/// 2. Top-Middle Animal Buddies placeholder sliver
/// 3. Center interactive raw Terminal Panel
/// 4. Collapsible Right Tickets placeholder Panel
pub struct CockpitShell {
    runtime: LiveRuntime,
    keep_alive: KeepAliveController<MacOsPowerAssertion>,
    keep_alive_popover_open: bool,
    keep_alive_error: Option<String>,
    power_poll_ticks: u32,
    focus_handle: FocusHandle,
    cached_snapshot: Option<TerminalSnapshot>,
    snapshot_dirty: bool,
    scroll_pixel_remainder: f32,
    next_session_label_number: u64,
    artifact_panel: ArtifactPanelHost,
    last_error: Option<String>,
    started_at: Instant,
    _activation_subscription: Subscription,
    _poll_task: Task<()>,
    _hot_reload_task: Task<()>,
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
        let multi_backend =
            MultiHostSessionBackend::new(local_host.id.clone(), LocalPtySessionBackend::new());
        let mut runtime = CockpitRuntime::new(
            local_host,
            multi_backend,
            initial_size,
            GhosttyTerminalBackend::new,
        );

        let mut last_error: Option<String> = None;
        match CodeBuddyConfig::load_default() {
            Ok(config) => {
                for remote_host_config in config.hosts {
                    let host = remote_host_config.to_host();
                    let host_id = host.id.clone();
                    if runtime
                        .controller()
                        .hosts()
                        .iter()
                        .any(|existing| existing.id == host_id)
                    {
                        if last_error.is_none() {
                            last_error = Some(format!("host already registered: {host_id}"));
                        }
                        continue;
                    }
                    // Construct remote backend BEFORE registering Host in controller (PROG-064).
                    let remote_backend = match RemoteTmuxSessionBackend::new(remote_host_config) {
                        Ok(backend) => backend,
                        Err(err) => {
                            if last_error.is_none() {
                                last_error = Some(err.to_string());
                            }
                            continue;
                        }
                    };
                    if let Err(err) = runtime.register_host(host) {
                        if last_error.is_none() {
                            last_error = Some(err.to_string());
                        }
                        continue;
                    }
                    runtime
                        .session_backend_mut()
                        .add_remote_host(host_id, remote_backend);
                }
            }
            Err(err) => {
                last_error = Some(err.to_string());
            }
        }

        let initial_title = default_shell_label();
        if let Err(err) = runtime.spawn_local_session(initial_title, None)
            && last_error.is_none()
        {
            last_error = Some(err.to_string());
        }
        if let Err(err) = runtime.set_window_focused(window.is_window_active())
            && last_error.is_none()
        {
            last_error = Some(err.to_string());
        }

        let keep_alive = KeepAliveController::new(MacOsPowerAssertion::new());

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);

        let activation_subscription = cx.observe_window_activation(window, |shell, window, cx| {
            let is_active = window.is_window_active();
            if let Err(err) = shell.runtime.set_window_focused(is_active) {
                shell.last_error = Some(err.to_string());
            }
            cx.notify();
        });

        let poll_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PTY_POLL_INTERVAL).await;
                let keep_running = this.update(cx, |shell, cx| {
                    let mut should_notify = false;
                    let now_ms = shell.elapsed_ms();
                    match shell.poll_and_adopt_remote_events(now_ms) {
                        Ok(true) => {
                            shell.snapshot_dirty = true;
                            should_notify = true;
                        }
                        Ok(false) => {}
                        Err(err) => {
                            shell.snapshot_dirty = true;
                            shell.last_error = Some(err.to_string());
                            should_notify = true;
                        }
                    }

                    // Poll power/display state every ~2s only while Keep Alive is active or the popover is visible.
                    if shell.keep_alive.is_enabled() || shell.keep_alive_popover_open {
                        // Clamp tick counter at u32::MAX so the >= threshold check still fires without overflowing.
                        shell.power_poll_ticks = shell.power_poll_ticks.saturating_add(1);
                        if shell.power_poll_ticks >= POWER_ENV_POLL_INTERVAL_TICKS {
                            shell.power_poll_ticks = 0;
                            if shell.poll_keep_alive_environment() {
                                should_notify = true;
                            }
                        }
                    } else {
                        shell.power_poll_ticks = 0;
                    }

                    if should_notify {
                        cx.notify();
                    }
                });
                if keep_running.is_err() {
                    break;
                }
            }
        });

        let hot_reload_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(ARTIFACT_HOT_RELOAD_INTERVAL)
                    .await;
                let handle =
                    match this.update(cx, |shell, _cx| shell.artifact_panel.hot_reload_handle()) {
                        Ok(handle) => handle,
                        Err(_) => break,
                    };
                let Some(handle) = handle else {
                    continue;
                };
                let poll_outcome = cx
                    .background_executor()
                    .spawn(async move { handle.poll_hot_reload() })
                    .await;
                let update_result = match poll_outcome {
                    Ok(Some(new_revision)) => this.update(cx, |shell, cx| {
                        shell.artifact_panel.apply_hot_reload(new_revision);
                        cx.notify();
                    }),
                    Ok(None) => Ok(()),
                    Err(err) => this.update(cx, |shell, cx| {
                        shell.artifact_panel.set_error(err.to_string());
                        cx.notify();
                    }),
                };
                if update_result.is_err() {
                    break;
                }
            }
        });

        Self {
            runtime,
            keep_alive,
            keep_alive_popover_open: false,
            keep_alive_error: None,
            power_poll_ticks: 0,
            focus_handle,
            cached_snapshot: None,
            snapshot_dirty: true,
            scroll_pixel_remainder: 0.0,
            next_session_label_number: INITIAL_SESSION_LABEL_NUMBER,
            artifact_panel: ArtifactPanelHost::new(),
            last_error,
            started_at: Instant::now(),
            _activation_subscription: activation_subscription,
            _poll_task: poll_task,
            _hot_reload_task: hot_reload_task,
        }
    }

    fn poll_and_adopt_remote_events(&mut self, now_ms: u64) -> Result<bool, CoreError> {
        let mut changed = false;
        let mut first_error: Option<CoreError> = None;

        let discovered = self.runtime.session_backend_mut().drain_discovered_panes();
        for pane in discovered {
            let title = pane.display_title();
            match self.runtime.adopt_session(
                &pane.host_id,
                title,
                pane.pane.working_directory.clone(),
            ) {
                Ok(session_id) => {
                    let viewport = self.runtime.viewport_size();
                    if let Err(err) = self
                        .runtime
                        .session_backend_mut()
                        .adopt_remote_pane(session_id, &pane, viewport)
                    {
                        if let Err(close_err) = self.runtime.close_session(session_id) {
                            eprintln!(
                                "code-buddy failed to roll back adopted session {session_id}: {close_err}"
                            );
                        }
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    } else {
                        changed = true;
                    }
                }
                Err(err) => {
                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                }
            }
        }

        match self.runtime.pump_events_at(now_ms) {
            Ok(pumped) => {
                changed |= pumped;
            }
            Err(err) => {
                changed = true;
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
        }

        match first_error {
            Some(err) => Err(err),
            None => Ok(changed),
        }
    }

    fn elapsed_ms(&self) -> u64 {
        // Clamp monotonic uptime to u64::MAX (~584 million years) so elapsed timestamps never fail.
        u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    pub(crate) fn spawn_new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let label_number = self.next_session_label_number;
        let title = format!("{} #{label_number}", default_shell_label());
        let result = self.runtime.spawn_local_session(title, None);
        self.finish_session_spawn(result, window, cx);
    }

    pub(crate) fn spawn_new_session_on_host(
        &mut self,
        host_id: HostId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label_number = self.next_session_label_number;
        let title = format!("{host_id} #{label_number}");
        let result = self
            .runtime
            .spawn_session(&host_id, title, None, Vec::new(), None);
        self.finish_session_spawn(result, window, cx);
    }

    fn finish_session_spawn(
        &mut self,
        result: Result<SessionId, CoreError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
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

    pub(crate) fn jump_next_attention_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.runtime.focus_next_attention_session().is_some() {
            self.last_error = None;
            self.snapshot_dirty = true;
            self.scroll_pixel_remainder = 0.0;
            self.focus_handle.focus(window);
            cx.notify();
        }
    }

    fn handle_jump_next_attention(
        &mut self,
        _: &JumpNextAttention,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.jump_next_attention_session(window, cx);
    }

    pub(crate) fn toggle_tickets_panel(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self.runtime.toggle_panel(PanelSlot::Tickets) {
            self.last_error = Some(err.to_string());
        } else {
            self.last_error = None;
        }
        cx.notify();
    }

    pub(crate) fn toggle_keep_alive(&mut self, cx: &mut Context<Self>) {
        match self.keep_alive.toggle() {
            Ok(state) => {
                self.last_error = None;
                self.power_poll_ticks = 0;
                if state.enabled || self.keep_alive_popover_open {
                    self.poll_keep_alive_environment();
                } else {
                    self.keep_alive_error = None;
                }
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    pub(crate) fn toggle_keep_alive_popover(&mut self, cx: &mut Context<Self>) {
        self.keep_alive_popover_open = !self.keep_alive_popover_open;
        self.power_poll_ticks = 0;
        if self.keep_alive_popover_open {
            self.poll_keep_alive_environment();
        }
        cx.notify();
    }

    fn poll_keep_alive_environment(&mut self) -> bool {
        let previous_env = self.keep_alive.environment();
        let previous_error = self.keep_alive_error.clone();
        match self.keep_alive.refresh_environment() {
            Ok(env) => {
                self.keep_alive_error = None;
                env != previous_env || previous_error.is_some()
            }
            Err(err) => {
                let next_error = Some(err.to_string());
                let changed = next_error != previous_error;
                self.keep_alive_error = next_error;
                changed
            }
        }
    }

    pub(crate) fn toggle_artifact_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.runtime.toggle_panel(PanelSlot::Artifact) {
            Ok(visible) => {
                if !visible {
                    self.artifact_panel.close();
                    self.focus_handle.focus(window);
                }
                self.last_error = None;
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    pub(crate) fn open_sample_wasm_artifact(&mut self, cx: &mut Context<Self>) {
        if !self.ensure_artifact_panel_open() {
            cx.notify();
            return;
        }
        if let Err(err) = self.artifact_panel.open_sample_wasm() {
            self.artifact_panel.set_error(err.to_string());
        }
        cx.notify();
    }

    pub(crate) fn open_sample_html_artifact(&mut self, cx: &mut Context<Self>) {
        if !self.ensure_artifact_panel_open() {
            cx.notify();
            return;
        }
        if let Err(err) = self.artifact_panel.open_sample_html() {
            self.artifact_panel.set_error(err.to_string());
        }
        cx.notify();
    }

    pub(crate) fn open_clipboard_artifact(&mut self, cx: &mut Context<Self>) {
        if !self.ensure_artifact_panel_open() {
            cx.notify();
            return;
        }
        let Some(raw) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            self.artifact_panel.set_error(
                "Clipboard is empty; copy an http(s) URL or local HTML/WASM path first.",
            );
            cx.notify();
            return;
        };
        if let Err(err) = self.artifact_panel.open_user_input(&raw) {
            self.artifact_panel.set_error(err.to_string());
        }
        cx.notify();
    }

    pub(crate) fn reload_artifact_panel(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self.artifact_panel.reload() {
            self.artifact_panel.set_error(err.to_string());
        }
        cx.notify();
    }

    pub(crate) fn close_artifact_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.artifact_panel.close();
        if self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::Artifact)
            && let Err(err) = self.runtime.toggle_panel(PanelSlot::Artifact)
        {
            self.last_error = Some(err.to_string());
        }
        self.focus_handle.focus(window);
        cx.notify();
    }

    pub(crate) fn sync_artifact_webview_bounds(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.artifact_panel.sync_bounds(bounds, window) {
            cx.notify();
        }
    }

    fn ensure_artifact_panel_open(&mut self) -> bool {
        if !self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::Artifact)
            && let Err(err) = self.runtime.toggle_panel(PanelSlot::Artifact)
        {
            self.last_error = Some(err.to_string());
            return false;
        }
        true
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
            if key.eq_ignore_ascii_case("t") {
                self.toggle_tickets_panel(cx);
                return true;
            }
            if key.eq_ignore_ascii_case("a") {
                self.toggle_artifact_panel(window, cx);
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
            .min_w_0()
            .h_full()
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
    fn render_artifact_launcher_bar(
        &self,
        artifact_visible: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let webview_status = if self.artifact_panel.is_webview_mounted() {
            "WKWebView mounted"
        } else {
            "WebKit unmounted"
        };

        div()
            .flex_shrink_0()
            .h(px(ARTIFACT_BAR_HEIGHT_PX))
            .w_full()
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .bg(rgb(theme::BG_PANEL))
            .border_t_1()
            .border_color(rgb(theme::BORDER_SUBTLE))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(webview_status),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("bar-open-sample-wasm")
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(rgb(theme::BG_SURFACE))
                            .border_1()
                            .border_color(rgb(theme::BORDER_SUBTLE))
                            .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|shell, _, _window, cx| {
                                    shell.open_sample_wasm_artifact(cx);
                                }),
                            )
                            .child("Sample WASM"),
                    )
                    .child(
                        div()
                            .id("bar-toggle-artifact-panel")
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(if artifact_visible {
                                rgb(theme::BG_SURFACE_ACTIVE)
                            } else {
                                rgb(theme::BG_SURFACE)
                            })
                            .border_1()
                            .border_color(if artifact_visible {
                                rgb(theme::BORDER_ACCENT)
                            } else {
                                rgb(theme::BORDER_SUBTLE)
                            })
                            .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
                            .text_xs()
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|shell, _, window, cx| {
                                    shell.toggle_artifact_panel(window, cx);
                                }),
                            )
                            .child(if artifact_visible {
                                "Hide Artifact (⌘⇧A)"
                            } else {
                                "Artifact Panel (⌘⇧A)"
                            }),
                    ),
            )
    }
}

impl Render for CockpitShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_focused = self.focus_handle.is_focused(window);
        let artifact_visible = self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::Artifact);
        if !artifact_visible && self.artifact_panel.is_webview_mounted() {
            self.artifact_panel.close();
        }
        let controller = self.runtime.controller();
        let tickets_visible = controller.is_panel_visible(PanelSlot::Tickets);
        let keep_alive_summary = self
            .keep_alive
            .summary(controller.hosts(), controller.sessions());
        let popover_open = self.keep_alive_popover_open;
        let keep_alive_error = self.keep_alive_error.clone();

        div()
            .id("code-buddy-root")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::handle_jump_next_attention))
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, _window, cx| {
                    if shell.keep_alive_popover_open {
                        shell.keep_alive_popover_open = false;
                        cx.notify();
                    }
                }),
            )
            .size_full()
            .flex()
            .flex_row()
            .bg(rgb(theme::BG_WINDOW))
            .text_color(rgb(theme::TEXT_PRIMARY))
            .child(render_sidebar_panel(controller, cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(render_buddies_sliver_panel(
                        controller,
                        &keep_alive_summary,
                        popover_open,
                        cx,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .w_full()
                            .min_w_0()
                            .min_h_0()
                            .flex()
                            .flex_row()
                            .child(self.render_terminal_panel(is_focused, cx))
                            .when(artifact_visible, |el| {
                                el.child(render_artifact_panel(&self.artifact_panel, cx))
                            }),
                    )
                    .child(self.render_artifact_launcher_bar(artifact_visible, cx))
                    .when(popover_open, |el| {
                        el.child(render_keep_alive_popover(
                            &keep_alive_summary,
                            keep_alive_error.as_deref(),
                            cx,
                        ))
                    }),
            )
            .when(tickets_visible, |el| el.child(render_tickets_panel()))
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
