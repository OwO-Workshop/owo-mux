use std::collections::{BTreeMap, HashSet};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use code_buddy_core::{
    ArtifactResolver, ArtifactTarget, CockpitRuntime, CodeBuddyConfig, ControlCommand,
    ControlError, CoreError, DispatchRequest, Host, HostId, HostKind, JsonValue,
    KeepAliveController, KeyModifiers, McpConfig, McpPolicy, PanelSlot, RegisteredWasmPanel,
    RepoSlug, SessionId, TerminalKeyInput, TerminalScroll, TerminalSize, TerminalSnapshot,
    ThemeColors, ThemePreset, TicketFilter, TicketId, TicketRecord, TicketsConfig,
    apply_buddy_note_command, apply_buddy_sprite_command, apply_layout_to_runtime,
    artifact_kind_wire_name, group_tickets, merge_watched_repos, plan_worktree_dispatch,
    serialize_panels_payload, serialize_session_payload, serialize_tickets_payload,
    session_id_to_json,
};
use gpui::{
    Bounds, ClipboardItem, Context, FocusHandle, KeyDownEvent, MouseButton, Pixels, ScrollDelta,
    ScrollWheelEvent, Subscription, Task, Window, canvas, div, prelude::*, px, rgb,
};

use crate::control_socket::UnixControlListener;
use crate::gh_tickets::load_tickets_config;
use crate::ghostty_backend::GhosttyTerminalBackend;
use crate::local_pty::LocalPtySessionBackend;
use crate::macos_power::MacOsPowerAssertion;
use crate::panels::{
    ArtifactPanelHost, BuddiesSliverState, KeepAlivePanelProps, TicketsPanelState,
    render_artifact_panel, render_buddies_sliver_panel, render_keep_alive_popover,
    render_sidebar_panel, render_tickets_panel,
};
use crate::remote_tmux::{MultiHostSessionBackend, RemoteTmuxSessionBackend};
use crate::terminal_canvas::{
    TERMINAL_LINE_HEIGHT_PX, TERMINAL_PADDING_PX, compute_terminal_size_from_pixels,
    measure_cell_width, paint_terminal_snapshot,
};
use crate::worktree_dispatch::{
    build_dispatch_spawn_command, discover_git_repo_from_dir, prepare_worktree_for_host,
};
use crate::{JumpNextAttention, LaunchOptions};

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
/// Canonical Host identifier for the local MacBook Pro running GPUI.
const LOCAL_HOST_ID: &str = "mbp";
/// Height of the compact bottom Artifact Panel launcher strip in logical pixels.
const ARTIFACT_BAR_HEIGHT_PX: f32 = 28.0;
/// Background polling interval for checking local HTML / Rust → WASM hot-reload changes off the UI thread.
const ARTIFACT_HOT_RELOAD_INTERVAL: Duration = Duration::from_millis(350);
/// Maximum wait for the GPUI main thread to execute a queued control command before returning a timeout error.
const CONTROL_COMMAND_REPLY_TIMEOUT: Duration = Duration::from_secs(25);

type LiveRuntime = CockpitRuntime<MultiHostSessionBackend, GhosttyTerminalBackend>;

struct PendingControlRequest {
    command: ControlCommand,
    reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
}

/// Top-level GPUI 4-panel desktop shell for Code Buddy.
///
/// Hosts the four canonical Panel slots:
/// 1. Left Sidebar Panel (Hosts & Sessions)
/// 2. Top-Middle Animal Buddies GPUI Metal sliver
/// 3. Center interactive raw Terminal Panel
/// 4. Collapsible Right Tickets Panel
pub struct CockpitShell {
    runtime: LiveRuntime,
    buddies: BuddiesSliverState,
    window_is_active: bool,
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
    tickets: TicketsPanelState,
    theme_preset: ThemePreset,
    theme_colors: ThemeColors,
    registered_wasm_panels: BTreeMap<String, RegisteredWasmPanel>,
    active_wasm_panel_id: Option<String>,
    pending_terminal_focus: bool,
    control_rx: Option<mpsc::Receiver<PendingControlRequest>>,
    _control_listener: Option<UnixControlListener>,
    started_at: Instant,
    _activation_subscription: Subscription,
    _poll_task: Task<()>,
    _hot_reload_task: Task<()>,
}

impl CockpitShell {
    /// Initializes the 4-panel shell with default launch options.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_with_options(LaunchOptions::default(), window, cx)
    }

    /// Initializes the 4-panel shell, spawns the first local PTY Session, starts the `0o600`
    /// control Unix domain socket listener, and starts PTY polling.
    pub fn new_with_options(
        options: LaunchOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_size = TerminalSize::new_clamped(
            INITIAL_TERMINAL_COLS,
            INITIAL_TERMINAL_ROWS,
            INITIAL_CELL_WIDTH_PX,
            INITIAL_CELL_HEIGHT_PX,
        );
        let local_host = Host::local(HostId::new(LOCAL_HOST_ID), "MacBook Pro");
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

        let (tickets_config, config_error) = match load_tickets_config() {
            Ok(config) => (config, None),
            Err(err) => (TicketsConfig::default(), Some(err.to_string())),
        };
        let tickets = TicketsPanelState::new(tickets_config, config_error);

        let initial_title = default_shell_label();
        if let Err(err) = runtime.spawn_local_session(initial_title, None)
            && last_error.is_none()
        {
            last_error = Some(err.to_string());
        }
        let window_is_active = window.is_window_active();
        if let Err(err) = runtime.set_window_focused(window_is_active)
            && last_error.is_none()
        {
            last_error = Some(err.to_string());
        }

        let keep_alive = KeepAliveController::new(MacOsPowerAssertion::new());

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);

        let activation_subscription = cx.observe_window_activation(window, |shell, window, cx| {
            let is_active = window.is_window_active();
            shell.window_is_active = is_active;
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

                    if shell.drain_control_commands(cx) {
                        should_notify = true;
                    }

                    if shell.window_is_active
                        && shell
                            .buddies
                            .poll_frame_changed(shell.runtime.controller(), now_ms)
                    {
                        should_notify = true;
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

        let (control_rx, control_listener, control_error) = start_control_socket_listener(&options);
        if let Some(err_msg) = control_error
            && last_error.is_none()
        {
            last_error = Some(err_msg);
        }

        let mut shell = Self {
            runtime,
            buddies: BuddiesSliverState::new(),
            window_is_active,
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
            tickets,
            theme_preset: ThemePreset::Midnight,
            theme_colors: ThemeColors::default(),
            registered_wasm_panels: BTreeMap::new(),
            active_wasm_panel_id: None,
            pending_terminal_focus: false,
            control_rx,
            _control_listener: control_listener,
            started_at: Instant::now(),
            _activation_subscription: activation_subscription,
            _poll_task: poll_task,
            _hot_reload_task: hot_reload_task,
        };
        shell.refresh_tickets(cx);
        shell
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

    fn drain_control_commands(&mut self, cx: &mut Context<Self>) -> bool {
        let mut pending = Vec::new();
        if let Some(rx) = &self.control_rx {
            while let Ok(request) = rx.try_recv() {
                pending.push(request);
            }
        }
        let mut ui_changed = false;
        for request in pending {
            ui_changed |= self.execute_control_command(request.command, request.reply, cx);
        }
        ui_changed
    }

    fn execute_control_command(
        &mut self,
        command: ControlCommand,
        reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
        cx: &mut Context<Self>,
    ) -> bool {
        match command {
            ControlCommand::DispatchTicket {
                ticket_id,
                host_id,
                agent,
            } => {
                self.execute_control_dispatch_ticket(ticket_id, host_id, agent, reply, cx);
                false
            }
            other => {
                let (result, changed) = self.execute_sync_control_command(other, cx);
                let _ = reply.send(result);
                changed
            }
        }
    }

    fn execute_sync_control_command(
        &mut self,
        command: ControlCommand,
        cx: &mut Context<Self>,
    ) -> (Result<JsonValue, ControlError>, bool) {
        match command {
            ControlCommand::ListPanels => (
                Ok(serialize_panels_payload(
                    self.runtime.controller().panels(),
                    &self.registered_wasm_panels,
                    self.active_wasm_panel_id.as_deref(),
                )),
                false,
            ),
            ControlCommand::OpenArtifact { target, title } => {
                let resolved = match ArtifactResolver::resolve_user_input(&target) {
                    Ok(resolved) => resolved,
                    Err(err) => return (Err(ControlError::Artifact(err)), false),
                };
                let kind = resolved.kind();
                let display_title = title.unwrap_or_else(|| resolved.display_label());
                if let Err(err) = self.runtime.set_panel_visible(PanelSlot::Artifact, true) {
                    return (Err(ControlError::Core(err)), false);
                }
                if let Err(err) = self.artifact_panel.open_artifact(resolved) {
                    self.artifact_panel.set_error(err.to_string());
                    return (Err(ControlError::Core(err)), true);
                }
                self.active_wasm_panel_id = None;
                let mut out = BTreeMap::new();
                out.insert("opened".into(), JsonValue::Bool(true));
                out.insert(
                    "kind".into(),
                    JsonValue::String(artifact_kind_wire_name(kind).into()),
                );
                out.insert("target".into(), JsonValue::String(target));
                out.insert("title".into(), JsonValue::String(display_title));
                out.insert(
                    "url".into(),
                    match self.artifact_panel.active_url() {
                        Some(url) => JsonValue::String(url.to_string()),
                        None => JsonValue::Null,
                    },
                );
                out.insert(
                    "revision".into(),
                    match self.artifact_panel.revision() {
                        Some(rev) => JsonValue::Integer(i64::try_from(rev).unwrap_or(i64::MAX)),
                        None => JsonValue::Null,
                    },
                );
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::RegisterWasmPanel {
                id,
                path,
                title,
                open,
            } => {
                let resolved = match ArtifactResolver::resolve_target(
                    &ArtifactTarget::WasmModuleDirectory(path.clone()),
                ) {
                    Ok(resolved) => resolved,
                    Err(err) => return (Err(ControlError::Artifact(err)), false),
                };
                let kind = resolved.kind();
                let display_title = title.unwrap_or_else(|| id.clone());
                let entry = RegisteredWasmPanel {
                    id: id.clone(),
                    title: display_title.clone(),
                    path: path.clone(),
                    resolved: resolved.clone(),
                };
                if open {
                    if let Err(err) = self.runtime.set_panel_visible(PanelSlot::Artifact, true) {
                        return (Err(ControlError::Core(err)), false);
                    }
                    if let Err(err) = self.artifact_panel.open_artifact(resolved) {
                        self.artifact_panel.set_error(err.to_string());
                        return (Err(ControlError::Core(err)), true);
                    }
                    self.active_wasm_panel_id = Some(id.clone());
                }
                self.registered_wasm_panels.insert(id.clone(), entry);
                let mut out = BTreeMap::new();
                out.insert("id".into(), JsonValue::String(id));
                out.insert("title".into(), JsonValue::String(display_title));
                out.insert("path".into(), JsonValue::String(path));
                out.insert(
                    "kind".into(),
                    JsonValue::String(artifact_kind_wire_name(kind).into()),
                );
                out.insert("opened".into(), JsonValue::Bool(open));
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::ReloadPanel { panel_id } => {
                let target_id = panel_id.unwrap_or_else(|| "artifact".into());
                if target_id == "tickets" {
                    self.refresh_tickets(cx);
                    let mut out = BTreeMap::new();
                    out.insert("reloaded".into(), JsonValue::Bool(true));
                    out.insert("panel_id".into(), JsonValue::String(target_id));
                    return (Ok(JsonValue::Object(out)), true);
                }
                if let Some(registered) = self.registered_wasm_panels.get(&target_id).cloned() {
                    let re_resolved = match ArtifactResolver::resolve_target(
                        &ArtifactTarget::WasmModuleDirectory(registered.path.clone()),
                    ) {
                        Ok(resolved) => resolved,
                        Err(err) => return (Err(ControlError::Artifact(err)), false),
                    };
                    if let Err(err) = self.runtime.set_panel_visible(PanelSlot::Artifact, true) {
                        return (Err(ControlError::Core(err)), false);
                    }
                    if let Err(err) = self.artifact_panel.open_artifact(re_resolved.clone()) {
                        self.artifact_panel.set_error(err.to_string());
                        return (Err(ControlError::Core(err)), true);
                    }
                    if let Some(entry) = self.registered_wasm_panels.get_mut(&target_id) {
                        entry.resolved = re_resolved;
                    }
                    self.active_wasm_panel_id = Some(target_id.clone());
                } else if target_id == "artifact" {
                    if let Err(err) = self.artifact_panel.reload() {
                        self.artifact_panel.set_error(err.to_string());
                        return (Err(ControlError::Core(err)), true);
                    }
                } else {
                    return (
                        Err(ControlError::ExecutionFailed(format!(
                            "unknown panel id `{target_id}`"
                        ))),
                        false,
                    );
                }
                let mut out = BTreeMap::new();
                out.insert("reloaded".into(), JsonValue::Bool(true));
                out.insert("panel_id".into(), JsonValue::String(target_id));
                out.insert(
                    "revision".into(),
                    match self.artifact_panel.revision() {
                        Some(rev) => JsonValue::Integer(i64::try_from(rev).unwrap_or(i64::MAX)),
                        None => JsonValue::Null,
                    },
                );
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::SetLayout {
                preset,
                sidebar,
                buddies_sliver,
                tickets,
                artifact,
            } => {
                let res = apply_layout_to_runtime(
                    &mut self.runtime,
                    preset,
                    sidebar,
                    buddies_sliver,
                    tickets,
                    artifact,
                );
                if res.is_ok() {
                    if !self
                        .runtime
                        .controller()
                        .is_panel_visible(PanelSlot::Artifact)
                    {
                        self.artifact_panel.close();
                    }
                    if !self
                        .runtime
                        .controller()
                        .is_panel_visible(PanelSlot::Tickets)
                    {
                        self.tickets.cancel_dispatch();
                    }
                }
                let changed = res.is_ok();
                (res, changed)
            }
            ControlCommand::SetTheme { preset, overrides } => {
                if let Some(next_preset) = preset {
                    self.theme_preset = next_preset;
                    self.theme_colors = ThemeColors::from_preset(next_preset);
                }
                self.theme_colors = self.theme_colors.with_overrides(&overrides);
                let mut out = BTreeMap::new();
                out.insert(
                    "preset".into(),
                    JsonValue::String(self.theme_preset.as_str().into()),
                );
                out.insert("colors".into(), self.theme_colors.to_json());
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::SetBuddySprite { session_id, sprite } => {
                let res = apply_buddy_sprite_command(
                    self.runtime.controller(),
                    &mut self.buddies.controller,
                    session_id,
                    sprite,
                );
                let changed = res.is_ok();
                (res, changed)
            }
            ControlCommand::SetBuddyNote { session_id, note } => {
                let res = apply_buddy_note_command(
                    self.runtime.controller(),
                    &mut self.buddies.controller,
                    session_id,
                    note,
                );
                let changed = res.is_ok();
                (res, changed)
            }
            ControlCommand::ListSessions { host_id, status } => {
                let controller = self.runtime.controller();
                let active_id = controller.active_session_id();
                let projected = self
                    .buddies
                    .controller
                    .project_buddies(controller, self.elapsed_ms());
                let sessions: Vec<JsonValue> = controller
                    .sessions()
                    .iter()
                    .filter(|s| host_id.as_ref().is_none_or(|h| &s.host_id == h))
                    .filter(|s| status.is_none_or(|st| s.status == st))
                    .map(|session| {
                        let view = projected.iter().find(|b| b.session_id == session.id);
                        serialize_session_payload(session, active_id, view)
                    })
                    .collect();
                let mut out = BTreeMap::new();
                out.insert("sessions".into(), JsonValue::Array(sessions));
                out.insert(
                    "active_session_id".into(),
                    match active_id {
                        Some(id) => session_id_to_json(id),
                        None => JsonValue::Null,
                    },
                );
                (Ok(JsonValue::Object(out)), false)
            }
            ControlCommand::GetSessionStatus { session_id } => {
                let controller = self.runtime.controller();
                let Some(session) = controller.session(session_id) else {
                    return (
                        Err(ControlError::Core(CoreError::UnknownSession(session_id))),
                        false,
                    );
                };
                let projected = self
                    .buddies
                    .controller
                    .project_buddies(controller, self.elapsed_ms());
                let view = projected.iter().find(|b| b.session_id == session_id);
                (
                    Ok(serialize_session_payload(
                        session,
                        controller.active_session_id(),
                        view,
                    )),
                    false,
                )
            }
            ControlCommand::FocusSession { session_id } => {
                if let Err(err) = self.runtime.focus_session(session_id) {
                    return (Err(ControlError::Core(err)), false);
                }
                self.last_error = None;
                self.snapshot_dirty = true;
                self.scroll_pixel_remainder = 0.0;
                self.pending_terminal_focus = true;
                self.update_current_repo_from_active_session();
                let mut out = BTreeMap::new();
                out.insert("focused".into(), JsonValue::Bool(true));
                out.insert("active_session_id".into(), session_id_to_json(session_id));
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::ListTickets { state, repository } => (
                Ok(serialize_tickets_payload(
                    self.runtime.controller().tickets(),
                    state,
                    repository.as_ref(),
                )),
                false,
            ),
            ControlCommand::CreateSession {
                host_id,
                title,
                working_directory,
                program,
                args,
            } => {
                let target_host = host_id.unwrap_or_else(|| HostId::new(LOCAL_HOST_ID));
                let label_number = self.next_session_label_number;
                let session_title =
                    title.unwrap_or_else(|| format!("{target_host} #{label_number}"));
                match self.runtime.spawn_session(
                    &target_host,
                    session_title.clone(),
                    program,
                    args,
                    working_directory.clone(),
                ) {
                    Ok(session_id) => {
                        if let Some(next_number) = self.next_session_label_number.checked_add(1) {
                            self.next_session_label_number = next_number;
                        }
                        self.last_error = None;
                        self.snapshot_dirty = true;
                        self.scroll_pixel_remainder = 0.0;
                        self.pending_terminal_focus = true;
                        let mut out = BTreeMap::new();
                        out.insert("session_id".into(), session_id_to_json(session_id));
                        out.insert("host_id".into(), JsonValue::String(target_host.to_string()));
                        out.insert("title".into(), JsonValue::String(session_title));
                        out.insert(
                            "working_directory".into(),
                            match working_directory {
                                Some(dir) => JsonValue::String(dir),
                                None => JsonValue::Null,
                            },
                        );
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::SendKeys {
                session_id,
                text,
                enter,
                bracketed_paste,
            } => {
                let sent_result = if bracketed_paste {
                    self.runtime
                        .send_paste_to_session(session_id, &text)
                        .and_then(|count| {
                            if enter {
                                self.runtime.send_raw_input(session_id, b"\r")?;
                                Ok(count.saturating_add(1))
                            } else {
                                Ok(count)
                            }
                        })
                } else {
                    let mut payload = text.into_bytes();
                    if enter {
                        payload.push(b'\r');
                    }
                    let count = payload.len();
                    self.runtime
                        .send_raw_input(session_id, &payload)
                        .map(|()| count)
                };
                match sent_result {
                    Ok(sent_bytes) => {
                        self.last_error = None;
                        self.snapshot_dirty = true;
                        let mut out = BTreeMap::new();
                        out.insert("session_id".into(), session_id_to_json(session_id));
                        out.insert(
                            "sent_bytes".into(),
                            JsonValue::Integer(i64::try_from(sent_bytes).unwrap_or(i64::MAX)),
                        );
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::DispatchTicket { .. } => (
                Err(ControlError::ExecutionFailed(
                    "dispatch_ticket must run on the async dispatcher".into(),
                )),
                false,
            ),
        }
    }

    fn execute_control_dispatch_ticket(
        &mut self,
        ticket_id: TicketId,
        host_id: Option<HostId>,
        agent: Option<String>,
        reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
        cx: &mut Context<Self>,
    ) {
        if let Some(&existing_session) = self
            .runtime
            .controller()
            .linked_sessions_by_ticket()
            .get(&ticket_id)
        {
            let _ = reply.send(Err(ControlError::ExecutionFailed(format!(
                "ticket {ticket_id} is already linked to active {existing_session}"
            ))));
            return;
        }
        let Some(record) = self
            .tickets
            .records
            .iter()
            .find(|candidate| candidate.id == ticket_id)
            .cloned()
        else {
            let _ = reply.send(Err(ControlError::Core(CoreError::UnknownTicket(ticket_id))));
            return;
        };
        let target_host_id = host_id.unwrap_or_else(|| self.tickets.config.default_host.clone());
        let Some(host) = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .find(|candidate| candidate.id == target_host_id)
            .cloned()
        else {
            let _ = reply.send(Err(ControlError::Core(CoreError::UnknownHost(
                target_host_id,
            ))));
            return;
        };
        let Some(repo_root) = self
            .tickets
            .resolve_repo_root_for_host(&record.repository, Some(&host.kind))
        else {
            let _ = reply.send(Err(ControlError::ExecutionFailed(format!(
                "no local or configured repo path found for {} on host `{}`",
                record.repository, host.id
            ))));
            return;
        };
        let agent_command = agent.unwrap_or_else(|| self.tickets.config.default_agent.clone());
        let plan = match plan_worktree_dispatch(&DispatchRequest {
            ticket: record,
            host_id: host.id.clone(),
            repo_root,
            agent_command,
        }) {
            Ok(plan) => plan,
            Err(err) => {
                let _ = reply.send(Err(ControlError::Core(err)));
                return;
            }
        };

        let source = self.tickets.source.clone();
        cx.spawn(async move |this, cx| {
            let background_plan = plan.clone();
            let background_host = host.clone();
            let worktree_result = cx
                .background_executor()
                .spawn(async move { prepare_worktree_for_host(&background_plan, &background_host) })
                .await;

            let update_outcome = this.update(cx, |shell, cx| match worktree_result {
                Ok(_) => {
                    let login_shell = LocalPtySessionBackend::default_login_shell();
                    let spawn_command = build_dispatch_spawn_command(&plan, &host, &login_shell);
                    match shell.runtime.spawn_session(
                        &plan.host_id,
                        plan.session_title.clone(),
                        spawn_command.program,
                        spawn_command.args,
                        spawn_command.working_directory,
                    ) {
                        Ok(session_id) => {
                            if let Err(err) = shell.runtime.link_session_to_ticket(
                                session_id,
                                plan.ticket_id.clone(),
                                Some(plan.buddy_note.clone()),
                            ) {
                                shell.tickets.status_error = Some(err.to_string());
                            }
                            shell.update_current_repo_from_active_session();
                            shell.sync_tickets_to_controller();
                            shell.last_error = None;
                            shell.snapshot_dirty = true;
                            shell.scroll_pixel_remainder = 0.0;
                            shell.pending_terminal_focus = true;

                            let claim_repo = plan.repository.clone();
                            let claim_number = plan.issue_number;
                            let claim_task = cx.spawn(async move |this, cx| {
                                let claim_result =
                                    cx.background_executor()
                                        .spawn(async move {
                                            source.claim(&claim_repo, claim_number).await
                                        })
                                        .await;
                                if let Err(err) = claim_result {
                                    let _ = this.update(cx, |shell, cx| {
                                        shell.tickets.status_error =
                                            Some(format!("Claim failed: {err}"));
                                        cx.notify();
                                    });
                                }
                            });
                            shell.tickets.claim_task = Some(claim_task);
                            cx.notify();

                            let mut out = BTreeMap::new();
                            out.insert("session_id".into(), session_id_to_json(session_id));
                            out.insert(
                                "ticket_id".into(),
                                JsonValue::String(plan.ticket_id.as_str().into()),
                            );
                            out.insert("host_id".into(), JsonValue::String(host.id.to_string()));
                            out.insert(
                                "branch".into(),
                                JsonValue::String(plan.branch_name.clone()),
                            );
                            out.insert(
                                "worktree_path".into(),
                                JsonValue::String(plan.worktree_path.clone()),
                            );
                            let _ = reply.send(Ok(JsonValue::Object(out)));
                        }
                        Err(err) => {
                            let _ = reply.send(Err(ControlError::Core(err)));
                        }
                    }
                }
                Err(err) => {
                    let _ = reply.send(Err(ControlError::Core(err)));
                }
            });
            if update_outcome.is_err() {
                let _ = reply.send(Err(ControlError::ExecutionFailed(
                    "Code Buddy window closed during dispatch_ticket".into(),
                )));
            }
        })
        .detach();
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
        let close_result = self.runtime.close_session(session_id);
        self.buddies
            .controller
            .prune_closed_sessions(self.runtime.controller().sessions());
        if let Err(err) = close_result {
            self.last_error = Some(err.to_string());
        } else {
            self.last_error = None;
            self.snapshot_dirty = true;
            self.scroll_pixel_remainder = 0.0;
            self.update_current_repo_from_active_session();
            self.sync_tickets_to_controller();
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
            self.update_current_repo_from_active_session();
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
            self.update_current_repo_from_active_session();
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
        match self.runtime.toggle_panel(PanelSlot::Tickets) {
            Ok(is_visible) => {
                self.last_error = None;
                if !is_visible {
                    // Close and cancel any open Dispatch launcher so Enter never dispatches invisibly.
                    self.tickets.cancel_dispatch();
                }
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    pub(crate) fn set_ticket_filter(&mut self, filter: TicketFilter, cx: &mut Context<Self>) {
        self.tickets.filter = filter;
        self.tickets.rebuild_grouped(self.runtime.controller());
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
            self.update_current_repo_from_active_session();
            self.focus_handle.focus(window);
        }
        cx.notify();
    }

    pub(crate) fn open_dispatch_launcher(
        &mut self,
        ticket: TicketRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .tickets
            .dispatch_launcher
            .as_ref()
            .is_some_and(|launcher| launcher.launching)
        {
            return;
        }
        // If this Ticket is already linked to a live Session, focus it instead of dispatching twice.
        if self
            .runtime
            .controller()
            .linked_sessions_by_ticket()
            .contains_key(&ticket.id)
        {
            self.focus_ticket_by_id(&ticket.id, window, cx);
            return;
        }
        self.tickets
            .open_dispatch_launcher(ticket, self.runtime.controller());
        self.focus_handle.focus(window);
        cx.notify();
    }

    pub(crate) fn cancel_ticket_dispatch(&mut self, cx: &mut Context<Self>) {
        self.tickets.cancel_dispatch();
        cx.notify();
    }

    pub(crate) fn select_dispatch_host(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        let is_launching = self
            .tickets
            .dispatch_launcher
            .as_ref()
            .is_some_and(|launcher| launcher.launching);
        if is_launching {
            return;
        }
        let host_kind = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .find(|host| host.id == host_id)
            .map(|host| host.kind.clone());
        let repo_slug = self
            .tickets
            .dispatch_launcher
            .as_ref()
            .map(|launcher| launcher.ticket.repository.clone());
        let resolved_root = repo_slug.as_ref().and_then(|slug| {
            self.tickets
                .resolve_repo_root_for_host(slug, host_kind.as_ref())
        });
        if let Some(launcher) = &mut self.tickets.dispatch_launcher {
            launcher.selected_host_id = host_id;
            launcher.repo_root = resolved_root;
            launcher.error = None;
            launcher.recompute_preview();
            cx.notify();
        }
    }

    pub(crate) fn select_dispatch_agent(&mut self, agent: String, cx: &mut Context<Self>) {
        if let Some(launcher) = &mut self.tickets.dispatch_launcher {
            if launcher.launching {
                return;
            }
            launcher.selected_agent = agent;
            launcher.error = None;
            launcher.recompute_preview();
            cx.notify();
        }
    }

    pub(crate) fn refresh_tickets(&mut self, cx: &mut Context<Self>) {
        let local_dirs = self.collect_local_discovery_dirs();
        let pinned_repos = self.tickets.config.watched_repos.clone();
        let cached_discovered: Vec<RepoSlug> = self
            .tickets
            .local_discovered_repo_paths
            .keys()
            .cloned()
            .collect();
        let source = self.tickets.source.clone();

        self.tickets.loading = true;
        self.tickets.status_error = None;
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            let fetch_result = cx
                .background_executor()
                .spawn(async move {
                    let mut newly_discovered_paths: BTreeMap<RepoSlug, String> = BTreeMap::new();
                    let mut dir_cache_updates: Vec<(String, Option<RepoSlug>)> = Vec::new();
                    for dir in local_dirs {
                        if let Some((slug, root)) = discover_git_repo_from_dir(&dir) {
                            newly_discovered_paths.entry(slug.clone()).or_insert(root);
                            dir_cache_updates.push((dir, Some(slug)));
                        } else {
                            dir_cache_updates.push((dir, None));
                        }
                    }

                    let mut all_discovered = cached_discovered;
                    for slug in newly_discovered_paths.keys() {
                        if !all_discovered.contains(slug) {
                            all_discovered.push(slug.clone());
                        }
                    }
                    let watched_repos = merge_watched_repos(&pinned_repos, &all_discovered);

                    let mut succeeded_repos: HashSet<RepoSlug> = HashSet::new();
                    let mut fetched = Vec::new();
                    let mut errors = Vec::new();
                    for repo in &watched_repos {
                        match source.list_open(repo).await {
                            Ok(mut open_tickets) => {
                                succeeded_repos.insert(repo.clone());
                                fetched.append(&mut open_tickets);
                            }
                            Err(err) => {
                                errors.push(err.to_string());
                            }
                        }
                    }
                    let combined_error = if errors.is_empty() {
                        None
                    } else {
                        Some(errors.join(" | "))
                    };
                    (
                        newly_discovered_paths,
                        dir_cache_updates,
                        succeeded_repos,
                        fetched,
                        combined_error,
                    )
                })
                .await;

            let _ = this.update(cx, |shell, cx| {
                let (
                    newly_discovered_paths,
                    dir_cache_updates,
                    succeeded_repos,
                    mut fetched,
                    combined_error,
                ) = fetch_result;

                for (slug, root) in newly_discovered_paths {
                    shell
                        .tickets
                        .local_discovered_repo_paths
                        .entry(slug)
                        .or_insert(root);
                }
                for (dir, slug) in dir_cache_updates {
                    shell.tickets.dir_repo_cache.insert(dir, slug);
                }

                // Preserve prior cached records for any repo whose refresh failed (RULE-025).
                if !succeeded_repos.is_empty() || combined_error.is_none() {
                    let mut merged: Vec<TicketRecord> = shell
                        .tickets
                        .records
                        .iter()
                        .filter(|existing| !succeeded_repos.contains(&existing.repository))
                        .cloned()
                        .collect();
                    merged.append(&mut fetched);
                    shell.tickets.records = merged;
                }

                shell.tickets.loading = false;
                shell.tickets.status_error = combined_error;
                shell.update_current_repo_from_active_session();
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
        let plan = match &launcher.cached_preview {
            Ok(plan) => plan.clone(),
            Err(_) => return,
        };
        if self
            .runtime
            .controller()
            .linked_sessions_by_ticket()
            .contains_key(&plan.ticket_id)
        {
            let ticket_id = plan.ticket_id.clone();
            self.tickets.cancel_dispatch();
            self.focus_ticket_by_id(&ticket_id, window, cx);
            return;
        }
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
        self.tickets.dispatch_generation = self.tickets.dispatch_generation.wrapping_add(1);
        let dispatch_generation = self.tickets.dispatch_generation;
        let source = self.tickets.source.clone();
        self.focus_handle.focus(window);
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            let background_plan = plan.clone();
            let background_host = host.clone();
            let worktree_result = cx
                .background_executor()
                .spawn(async move { prepare_worktree_for_host(&background_plan, &background_host) })
                .await;

            let _ = this.update(cx, |shell, cx| {
                if shell.tickets.dispatch_generation != dispatch_generation {
                    return;
                }
                match worktree_result {
                    Ok(_) => {
                        let login_shell = LocalPtySessionBackend::default_login_shell();
                        let spawn_command =
                            build_dispatch_spawn_command(&plan, &host, &login_shell);
                        match shell.runtime.spawn_session(
                            &plan.host_id,
                            plan.session_title.clone(),
                            spawn_command.program,
                            spawn_command.args,
                            spawn_command.working_directory,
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
                                shell.tickets.dispatch_task = None;
                                shell.update_current_repo_from_active_session();
                                shell.sync_tickets_to_controller();
                                shell.last_error = None;
                                shell.snapshot_dirty = true;
                                shell.scroll_pixel_remainder = 0.0;

                                // Claim the GitHub Issue asynchronously and surface any failure (RULE-025).
                                let claim_repo = plan.repository.clone();
                                let claim_number = plan.issue_number;
                                let claim_task = cx.spawn(async move |this, cx| {
                                    let claim_result = cx
                                        .background_executor()
                                        .spawn(async move {
                                            source.claim(&claim_repo, claim_number).await
                                        })
                                        .await;
                                    if let Err(err) = claim_result {
                                        let _ = this.update(cx, |shell, cx| {
                                            shell.tickets.status_error =
                                                Some(format!("Claim failed: {err}"));
                                            cx.notify();
                                        });
                                    }
                                });
                                shell.tickets.claim_task = Some(claim_task);
                            }
                            Err(err) => {
                                if let Some(active_launcher) = &mut shell.tickets.dispatch_launcher
                                    && active_launcher.ticket.id == plan.ticket_id
                                {
                                    active_launcher.launching = false;
                                    active_launcher.error = Some(err.to_string());
                                }
                            }
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        if let Some(active_launcher) = &mut shell.tickets.dispatch_launcher
                            && active_launcher.ticket.id == plan.ticket_id
                        {
                            active_launcher.launching = false;
                            active_launcher.error = Some(err.to_string());
                        }
                        cx.notify();
                    }
                }
            });
        });

        self.tickets.dispatch_task = Some(task);
    }

    fn collect_local_discovery_dirs(&self) -> Vec<String> {
        let controller = self.runtime.controller();
        let mut dirs = Vec::new();
        if let Ok(cwd) = std::env::current_dir()
            && let Some(cwd_str) = cwd.to_str()
        {
            dirs.push(cwd_str.to_string());
        }
        for session in controller.sessions() {
            let is_local = controller
                .hosts()
                .iter()
                .find(|host| host.id == session.host_id)
                .is_some_and(|host| host.kind == HostKind::Local);
            if !is_local {
                continue;
            }
            if let Some(dir) = &session.working_directory
                && !dirs.contains(dir)
            {
                dirs.push(dir.clone());
            }
        }
        dirs
    }

    fn update_current_repo_from_active_session(&mut self) {
        let controller = self.runtime.controller();
        let next_repo = controller
            .active_session_id()
            .and_then(|active_id| controller.session(active_id))
            .and_then(|session| {
                session
                    .linked_ticket_id
                    .as_ref()
                    .and_then(RepoSlug::from_ticket_id)
                    .or_else(|| {
                        session
                            .working_directory
                            .as_ref()
                            .and_then(|dir| self.tickets.dir_repo_cache.get(dir))
                            .and_then(Clone::clone)
                    })
            })
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .and_then(|cwd| cwd.to_str().map(ToString::to_string))
                    .and_then(|cwd| self.tickets.dir_repo_cache.get(&cwd))
                    .and_then(Clone::clone)
            });

        self.tickets.current_repo = next_repo;
        self.tickets.rebuild_grouped(self.runtime.controller());
    }

    fn sync_tickets_to_controller(&mut self) {
        let linked = self.runtime.controller().linked_sessions_by_ticket();
        let all_grouped = group_tickets(
            &self.tickets.records,
            &linked,
            TicketFilter::AllWatchedRepos,
            None,
        );
        let domain_tickets = all_grouped
            .frontier
            .iter()
            .chain(all_grouped.active.iter())
            .chain(all_grouped.blocked.iter())
            .map(|ticket| {
                ticket
                    .record
                    .to_domain_ticket(ticket.state, ticket.linked_session_id)
            })
            .collect();
        self.runtime.sync_tickets(domain_tickets);
        self.tickets.rebuild_grouped(self.runtime.controller());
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

        if self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::Tickets)
            && self.tickets.has_open_dispatch_launcher()
        {
            if !modifiers.control && !modifiers.alt && !modifiers.shift {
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
                    _ => {
                        // Prevent stray unmodified keys from typing blindly into the terminal while confirming Dispatch.
                        cx.stop_propagation();
                        return;
                    }
                }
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
                        self.update_current_repo_from_active_session();
                        self.focus_handle.focus(window);
                        cx.notify();
                    }
                    return true;
                }
                "down" => {
                    if self.runtime.focus_next_session().is_some() {
                        self.snapshot_dirty = true;
                        self.scroll_pixel_remainder = 0.0;
                        self.update_current_repo_from_active_session();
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
                        self.update_current_repo_from_active_session();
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
        let colors = self.theme_colors;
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
            .bg(rgb(colors.bg_window))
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
                        .bg(rgb(colors.status_error))
                        .text_xs()
                        .text_color(rgb(colors.bg_window))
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
                    .text_color(rgb(colors.text_secondary))
                    .child("Press ⌘N to start a local interactive Terminal Session.")
            })
    }
    fn render_artifact_launcher_bar(
        &self,
        artifact_visible: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = self.theme_colors;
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
            .bg(rgb(colors.bg_panel))
            .border_t_1()
            .border_color(rgb(colors.border_subtle))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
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
                            .bg(rgb(colors.bg_surface))
                            .border_1()
                            .border_color(rgb(colors.border_subtle))
                            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                            .text_xs()
                            .text_color(rgb(colors.text_secondary))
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
                                rgb(colors.bg_surface_active)
                            } else {
                                rgb(colors.bg_surface)
                            })
                            .border_1()
                            .border_color(if artifact_visible {
                                rgb(colors.border_accent)
                            } else {
                                rgb(colors.border_subtle)
                            })
                            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                            .text_xs()
                            .text_color(rgb(colors.text_primary))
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
        if self.pending_terminal_focus {
            self.pending_terminal_focus = false;
            self.focus_handle.focus(window);
        }
        let colors = self.theme_colors;
        let is_focused = self.focus_handle.is_focused(window);
        let artifact_visible = self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::Artifact);
        if !artifact_visible && self.artifact_panel.is_webview_mounted() {
            self.artifact_panel.close();
        }
        let controller = self.runtime.controller();
        let sidebar_visible = controller.is_panel_visible(PanelSlot::Sidebar);
        let buddies_visible = controller.is_panel_visible(PanelSlot::BuddiesSliver);
        let tickets_visible = controller.is_panel_visible(PanelSlot::Tickets);
        let keep_alive_summary = self
            .keep_alive
            .summary(controller.hosts(), controller.sessions());
        let popover_open = self.keep_alive_popover_open;
        let keep_alive_error = self.keep_alive_error.clone();
        let now_ms = self.elapsed_ms();
        let buddies_panel = buddies_visible.then(|| {
            render_buddies_sliver_panel(
                controller,
                &mut self.buddies,
                now_ms,
                KeepAlivePanelProps {
                    summary: &keep_alive_summary,
                    popover_open,
                },
                colors,
                window,
                cx,
            )
        });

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
            .bg(rgb(colors.bg_window))
            .text_color(rgb(colors.text_primary))
            .when(sidebar_visible, |el| {
                el.child(render_sidebar_panel(controller, colors, cx))
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .when_some(buddies_panel, |el, panel| el.child(panel))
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
                                el.child(render_artifact_panel(&self.artifact_panel, colors, cx))
                            }),
                    )
                    .child(self.render_artifact_launcher_bar(artifact_visible, cx))
                    .when(popover_open, |el| {
                        el.child(render_keep_alive_popover(
                            &keep_alive_summary,
                            keep_alive_error.as_deref(),
                            colors,
                            cx,
                        ))
                    }),
            )
            .when(tickets_visible, |el| {
                el.child(render_tickets_panel(controller, &self.tickets, colors, cx))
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

fn start_control_socket_listener(
    options: &LaunchOptions,
) -> (
    Option<mpsc::Receiver<PendingControlRequest>>,
    Option<UnixControlListener>,
    Option<String>,
) {
    let (config, config_error) = match McpConfig::load_default() {
        Ok(config) => (config, None),
        Err(err) => (McpConfig::default(), Some(err.to_string())),
    };
    let socket_path = match config.resolve_socket_path(options.socket_path.as_deref()) {
        Ok(path) => path,
        Err(err) => return (None, None, config_error.or_else(|| Some(err.to_string()))),
    };
    let policy = McpPolicy::with_orchestrate(options.allow_orchestrate || config.allow_orchestrate);
    let (tx, rx) = mpsc::channel::<PendingControlRequest>();

    match UnixControlListener::bind(socket_path, policy, move |command| {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        tx.send(PendingControlRequest {
            command,
            reply: reply_tx,
        })
        .map_err(|_| {
            ControlError::ExecutionFailed("Code Buddy UI loop is no longer running".into())
        })?;
        reply_rx
            .recv_timeout(CONTROL_COMMAND_REPLY_TIMEOUT)
            .map_err(|_| {
                ControlError::ExecutionFailed(
                    "timed out waiting for Code Buddy UI to handle control command".into(),
                )
            })?
    }) {
        Ok(listener) => (Some(rx), Some(listener), config_error),
        Err(ControlError::AlreadyListening { path }) => {
            eprintln!(
                "code-buddy control socket already owned by a live instance at {}; skipping bind",
                path.display()
            );
            (None, None, config_error)
        }
        Err(err) => (None, None, config_error.or_else(|| Some(err.to_string()))),
    }
}
