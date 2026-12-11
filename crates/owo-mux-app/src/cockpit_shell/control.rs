use super::*;
use owo_mux_core::{
    DrawerSectionTarget, SampleArtifactKind, SpeakTabTarget, TerminalRoleTarget,
    execute_reorder_sidebar_items, serialize_agent_profiles_payload, serialize_folder_payload,
};

/// Queued work item forwarded from `control.sock` or `PtyStreamHub` onto the GPUI thread.
pub(super) enum PendingControlAction {
    /// Validated, capability-authorized control command to execute on `CockpitShell`.
    Command(ControlCommand),
    /// Raw `stdin` bytes from an approved `Drive`-mode `ctl/pty_stream_attach` peer.
    PtyStreamStdin {
        /// Target Session identifier.
        session_id: SessionId,
        /// Raw terminal input bytes.
        bytes: Vec<u8>,
    },
    /// Notification that `PtyStreamHub`'s effective share mode changed for `session_id`.
    PtyStreamShareMode {
        /// Target Session identifier whose share mode should be synced from `PtyStreamHub`.
        session_id: SessionId,
    },
}

/// Request sent from the background `control.sock` listener onto the GPUI UI thread for execution.
pub(super) struct PendingControlRequest {
    /// Validated control command or internal PTY stream host action to execute on `CockpitShell`.
    pub(super) action: PendingControlAction,
    /// One-shot synchronous channel carrying the JSON result or error back to the socket handler.
    pub(super) reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
    /// Shared cancellation flag set by the socket thread if `CONTROL_COMMAND_REPLY_TIMEOUT` expires before execution.
    pub(super) timed_out: Arc<AtomicBool>,
}

/// Attaches durable `"tmux_pane_id"` (`String` or `Null`) onto a serialized Session JSON object.
pub(super) fn attach_tmux_pane_id_to_session_object(
    payload: &mut JsonValue,
    tmux_pane_id: Option<String>,
) {
    if let JsonValue::Object(map) = payload {
        map.insert(
            "tmux_pane_id".into(),
            match tmux_pane_id {
                Some(pane_id) => JsonValue::String(pane_id),
                None => JsonValue::Null,
            },
        );
    }
}

/// Attaches durable `"tmux_pane_id"` onto each Session entry inside a `list_sessions` JSON payload.
pub(super) fn attach_tmux_pane_ids_to_session_list<F>(payload: &mut JsonValue, lookup: F)
where
    F: Fn(SessionId) -> Option<String>,
{
    let JsonValue::Object(root) = payload else {
        return;
    };
    let Some(JsonValue::Array(sessions)) = root.get_mut("sessions") else {
        return;
    };
    for entry in sessions {
        let session_id = entry
            .as_object()
            .and_then(|map| map.get("session_id"))
            .and_then(JsonValue::as_u64)
            .map(SessionId::new);
        let pane_id = session_id.and_then(&lookup);
        attach_tmux_pane_id_to_session_object(entry, pane_id);
    }
}

/// Builds the `{"ok": true, <key>: <value>}` acknowledgement for fire-and-confirm control commands.
pub(super) fn control_ok_payload(key: &str, value: &str) -> JsonValue {
    let mut out = std::collections::BTreeMap::new();
    out.insert("ok".into(), JsonValue::Bool(true));
    out.insert(key.into(), JsonValue::String(value.into()));
    JsonValue::Object(out)
}

impl CockpitShell {
    /// Drains pending `control.sock` commands on the GPUI thread, skipping any whose caller already timed out.
    /// Returns `true` if any command mutated UI state requiring a repaint.
    pub(super) fn drain_control_commands(&mut self, cx: &mut Context<Self>) -> bool {
        let mut pending = Vec::new();
        if let Some(rx) = &self.control_rx {
            while let Ok(request) = rx.try_recv() {
                pending.push(request);
            }
        }
        let mut ui_changed = self.drain_config_reload_events(cx);
        ui_changed |= self.drain_ecosystem_state_events(cx);
        for request in pending {
            if self.control_rx.is_none() {
                break;
            }
            if request.timed_out.load(Ordering::SeqCst) {
                continue;
            }
            match request.action {
                PendingControlAction::Command(command) => {
                    ui_changed |=
                        self.execute_control_command(command, request.reply, request.timed_out, cx);
                }
                PendingControlAction::PtyStreamStdin { session_id, bytes } => {
                    self.runtime.set_timestamp_ms(self.elapsed_ms());
                    let result = self
                        .runtime
                        .write_stream_stdin(session_id, &bytes)
                        .map(|()| JsonValue::Null)
                        .map_err(ControlError::Core);
                    if result.is_ok() {
                        ui_changed = true;
                    }
                    let _ = request.reply.send(result);
                }
                PendingControlAction::PtyStreamShareMode { session_id } => {
                    let current_share_mode = self
                        .runtime
                        .pty_stream_hub()
                        .effective_share_mode(session_id);
                    if let Ok(changed) = self
                        .runtime
                        .set_session_share_mode(session_id, current_share_mode)
                    {
                        ui_changed |= changed;
                    }
                    let _ = request.reply.send(Ok(JsonValue::Null));
                }
            }
        }
        if ui_changed {
            self.reschedule_deadline_timer_if_sooner(cx);
        }
        ui_changed
    }

    /// Routes one validated `ControlCommand` to async (`dispatch_ticket`, `confirm_ticket_launcher`, `capture_screenshot`, `quit`) or synchronous handling.
    pub(super) fn execute_control_command(
        &mut self,
        command: ControlCommand,
        reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
        timed_out: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) -> bool {
        match command {
            ControlCommand::DispatchTicket {
                ticket_id,
                host_id,
                agent,
            } => {
                self.execute_control_dispatch_ticket(
                    ticket_id, host_id, agent, reply, timed_out, cx,
                );
                false
            }
            ControlCommand::ConfirmTicketLauncher => {
                self.execute_control_confirm_launcher(reply, timed_out, cx)
            }
            ControlCommand::CaptureScreenshot {
                window,
                open,
                output,
            } => {
                self.execute_control_capture_screenshot(window, open, output, reply, timed_out, cx);
                false
            }
            ControlCommand::BrowserScreenshot { output } => {
                self.center_webview.browser_screenshot_async(
                    output,
                    Box::new(move |result| {
                        if !timed_out.load(Ordering::SeqCst) {
                            let _ = reply.send(result.map_err(ControlError::Core));
                        }
                    }),
                );
                false
            }
            ControlCommand::BrowserClick { selector, x, y } => {
                self.dispatch_async_browser_eval(
                    self.center_webview
                        .browser_click_async(selector.as_deref(), x, y),
                    false,
                    reply,
                    timed_out,
                    cx,
                );
                false
            }
            ControlCommand::BrowserType { text, selector } => {
                self.dispatch_async_browser_eval(
                    self.center_webview
                        .browser_type_async(&text, selector.as_deref()),
                    false,
                    reply,
                    timed_out,
                    cx,
                );
                false
            }
            ControlCommand::BrowserKey { code, duration_ms } => {
                self.dispatch_async_browser_eval(
                    self.center_webview.browser_key_async(&code, duration_ms),
                    false,
                    reply,
                    timed_out,
                    cx,
                );
                false
            }
            ControlCommand::BrowserScroll {
                delta_x,
                delta_y,
                selector,
            } => {
                self.dispatch_async_browser_eval(
                    self.center_webview
                        .browser_scroll_async(delta_x, delta_y, selector.as_deref()),
                    false,
                    reply,
                    timed_out,
                    cx,
                );
                false
            }
            ControlCommand::BrowserDomSnapshot { max_chars } => {
                self.dispatch_async_browser_eval(
                    self.center_webview.browser_dom_snapshot_async(max_chars),
                    false,
                    reply,
                    timed_out,
                    cx,
                );
                false
            }
            ControlCommand::BrowserEvalJs { expr } => {
                self.dispatch_async_browser_eval(
                    self.center_webview.browser_eval_js_async(&expr),
                    true,
                    reply,
                    timed_out,
                    cx,
                );
                false
            }
            ControlCommand::NavigateUi {
                target: UiNavigationTarget::BorderlessFullScreen { enabled },
            } => {
                let target_name =
                    UiNavigationTarget::BorderlessFullScreen { enabled }.target_wire_name();
                let action_name =
                    UiNavigationTarget::BorderlessFullScreen { enabled }.action_wire_name();
                let window_handle = self.window_handle;
                cx.spawn(async move |this, cx| {
                    if timed_out.load(Ordering::SeqCst) {
                        return;
                    }
                    let update_res = window_handle.update(cx, |_, window, cx| {
                        let _ = this.update(cx, |shell, cx| {
                            match enabled {
                                Some(next) => shell.set_borderless_full_screen(next, window, cx),
                                None => shell.toggle_borderless_full_screen(window, cx),
                            }
                        });
                    });
                    let result = match update_res {
                        Ok(()) => this
                            .update(cx, |shell, cx| {
                                cx.notify();
                                let ui = shell.ui_state_snapshot(cx);
                                let windows = shell.windows_state_snapshot(cx);
                                serialize_navigate_ui_payload(target_name, action_name, &ui, &windows)
                            })
                            .map_err(|err| {
                                ControlError::ExecutionFailed(format!(
                                    "failed to inspect cockpit after borderless fullscreen toggle: {err}"
                                ))
                            }),
                        Err(err) => Err(ControlError::ExecutionFailed(format!(
                            "failed to access OwO Mux window for borderless fullscreen: {err}"
                        ))),
                    };
                    let _ = reply.send(result);
                })
                .detach();
                false
            }
            ControlCommand::Quit => {
                self.control_rx = None;
                self.persist_sessions_on_quit();
                let mut out = BTreeMap::new();
                out.insert("quitting".into(), JsonValue::Bool(true));
                out.insert("accepted".into(), JsonValue::Bool(true));
                out.insert("exiting".into(), JsonValue::Bool(true));
                let _ = reply.send(Ok(JsonValue::Object(out)));
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(CONTROL_QUIT_FLUSH_DELAY)
                        .await;
                    if let Err(err) = this.update(cx, |shell, _cx| {
                        shell.shutdown_sessions();
                        shell.shutdown_control_socket();
                        shell.shutdown_keep_alive();
                        shell.cleanup_remote_artifact_cache();
                    }) {
                        eprintln!("owo-mux control quit socket cleanup skipped: {err}");
                    }
                    if let Err(err) = cx.update(|cx| cx.quit()) {
                        eprintln!("owo-mux control quit dispatch failed: {err}");
                    }
                })
                .detach();
                false
            }
            other => {
                let (result, changed) = self.execute_sync_control_command(other, cx);
                let _ = reply.send(result);
                changed
            }
        }
    }

    /// Awaits an async `WKWebView` JS bridge reply on a background thread so the AppKit/GPUI main thread never blocks.
    fn dispatch_async_browser_eval(
        &mut self,
        started: Result<(u64, mpsc::Receiver<Result<JsonValue, String>>), CoreError>,
        wrap_as_value: bool,
        reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
        timed_out: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) {
        let (req_id, rx) = match started {
            Ok(pair) => pair,
            Err(err) => {
                let _ = reply.send(Err(ControlError::Core(err)));
                return;
            }
        };
        let bg = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let outcome = bg
                .spawn(async move {
                    match rx.recv_timeout(Duration::from_secs(5)) {
                        Ok(Ok(val)) => Ok(val),
                        Ok(Err(js_err)) => Err(ControlError::ExecutionFailed(js_err)),
                        Err(mpsc::RecvTimeoutError::Timeout) => Err(ControlError::ExecutionFailed(
                            "browser JS evaluation timed out after 5s".into(),
                        )),
                        Err(mpsc::RecvTimeoutError::Disconnected) => Err(
                            ControlError::ExecutionFailed(
                                "browser JS bridge channel disconnected".into(),
                            ),
                        ),
                    }
                })
                .await;
            if outcome.is_err() {
                let _ = this.update(cx, |shell, _| {
                    shell.center_webview.cancel_eval_request(req_id);
                });
            }
            if timed_out.load(Ordering::SeqCst) {
                return;
            }
            let payload = outcome.map(|val| {
                if wrap_as_value {
                    let mut out = BTreeMap::new();
                    out.insert("ok".into(), JsonValue::Bool(true));
                    out.insert("value".into(), val);
                    JsonValue::Object(out)
                } else if let JsonValue::Object(mut obj) = val {
                    obj.insert("ok".into(), JsonValue::Bool(true));
                    JsonValue::Object(obj)
                } else {
                    let mut out = BTreeMap::new();
                    out.insert("ok".into(), JsonValue::Bool(true));
                    out.insert("value".into(), val);
                    JsonValue::Object(out)
                }
            });
            let _ = reply.send(payload);
        })
        .detach();
    }

    /// Executes a synchronous `ControlCommand` against `CockpitShell`, returning `(json_result, ui_changed)`.
    pub(super) fn execute_sync_control_command(
        &mut self,
        command: ControlCommand,
        cx: &mut Context<Self>,
    ) -> (Result<JsonValue, ControlError>, bool) {
        match command {
            ControlCommand::GetState => {
                let controller = self.runtime.controller();
                let host_statuses = self.build_host_connection_statuses();
                let configured_tmux_hosts =
                    self.runtime.session_backend().configured_tmux_host_ids();
                let tmux_hosts_synced =
                    are_all_tmux_hosts_synced(&configured_tmux_hosts, &self.pruned_remote_hosts);
                let keep_alive_summary = self
                    .keep_alive
                    .summary(controller.hosts(), controller.sessions());
                let artifact = self.build_artifact_state_snapshot();
                let tickets = self.build_tickets_state_snapshot();
                let settings = self.settings_state_snapshot();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                let snapshot = CockpitStateSnapshot {
                    controller,
                    buddies: &self.buddies.controller,
                    now_ms: self.elapsed_ms(),
                    host_statuses: &host_statuses,
                    tmux_hosts_synced,
                    theme_preset: self.theme_preset,
                    theme_colors: self.theme_colors,
                    settings: &settings,
                    ui: &ui,
                    windows: &windows,
                    wasm_panels: &self.registered_wasm_panels,
                    active_wasm_panel_id: self.active_wasm_panel_id.as_deref(),
                    keep_alive_summary: &keep_alive_summary,
                    keep_alive_popover_open: false,
                    keep_alive_error: self.keep_alive_error.as_deref(),
                    artifact: &artifact,
                    center_view: self.center_webview.active_view(),
                    tickets: &tickets,
                    last_error: self.last_error.as_deref(),
                };
                (Ok(serialize_cockpit_state(&snapshot)), false)
            }
            ControlCommand::GetSettings => (
                Ok(serialize_settings_state_payload(
                    &self.settings_state_snapshot(),
                )),
                false,
            ),
            ControlCommand::GetRecentLogs { limit, level } => {
                (Ok(owo_mux_core::build_recent_logs_payload(limit, level)), false)
            }
            ControlCommand::UpdateSettings {
                theme_preset,
                custom_palette_id,
                attention_color,
                icon_pack,
                custom_buddy_id,
                apply_to_all,
                show_inline_buddies,
                default_sidebar_mode,
                terminal_font_size_px,
                ambient_visible,
                ambient_preset,
                custom_ambient_id,
                dangerously_skip_permissions,
                confirm_close_session,
                keep_alive_enabled,
                debug_mode,
                notifications,
                status_bar,
                terminal,
                reset_terminal_defaults,
                speak_tab_mode,
                control_tile_hidden,
                local_buddy_pack,
            } => {
                if let Some(ref pack_id) = local_buddy_pack
                    && !self
                        .local_buddy_packs
                        .iter()
                        .any(|pack| pack.id() == pack_id)
                {
                    return (
                        Err(ControlError::Asset(owo_mux_core::AssetError::NotFound {
                            category: owo_mux_core::AssetCategory::Buddy,
                            id: pack_id.clone(),
                        })),
                        false,
                    );
                }
                if let Some(ref custom_id) = custom_palette_id
                    && self.assets.palette(custom_id).is_none()
                {
                    return (
                        Err(ControlError::InvalidParams {
                            tool: "update_settings".into(),
                            message: format!(
                                "unknown theme preset `{custom_id}` (expected owo-brass, midnight, nord, gruvbox, catppuccin, tokyo_night, monochrome_dark, slate-light, monochrome_light, or a saved custom palette id)"
                            ),
                        }),
                        false,
                    );
                }
                if let Some(ref custom_id) = custom_ambient_id
                    && self.assets.ambient(custom_id).is_none()
                {
                    return (
                        Err(ControlError::InvalidParams {
                            tool: "update_settings".into(),
                            message: format!(
                                "unknown ambient preset `{custom_id}` (expected aurora_drift, liquid_plasma, breathing_moire, lava_flow, aquarium, space, assembly_line, corridor_crawl, torchlit_dungeon, or a saved custom ambient id)"
                            ),
                        }),
                        false,
                    );
                }
                let resolved_custom_buddy = match custom_buddy_id {
                    Some(Some(ref buddy_id)) => {
                        let Some(character) = self.resolve_custom_or_pack_character(buddy_id)
                        else {
                            return (
                                Err(ControlError::Asset(owo_mux_core::AssetError::NotFound {
                                    category: owo_mux_core::AssetCategory::Buddy,
                                    id: buddy_id.clone(),
                                })),
                                false,
                            );
                        };
                        Some(Some(character))
                    }
                    Some(None) => Some(None),
                    None => None,
                };
                if let Some(enabled) = keep_alive_enabled
                    && let Err(err) = self.set_keep_alive_enabled(enabled, cx)
                {
                    return (Err(ControlError::Core(err)), false);
                }
                if let Some(visible) = ambient_visible
                    && let Err(err) = self.set_ambient_visible(visible, cx)
                {
                    return (Err(ControlError::Core(err)), false);
                }
                if let Some(custom_id) = custom_palette_id {
                    if let Some(next_attention) = attention_color {
                        self.app_settings.attention_color = next_attention.to_option();
                        self.persist_settings_now();
                    }
                    self.set_custom_palette(&custom_id, cx);
                } else if theme_preset.is_some() || attention_color.is_some() {
                    let _ = self.apply_theme_update(
                        theme_preset,
                        attention_color.map(AttentionColorUpdate::to_option),
                        None,
                        cx,
                    );
                }
                if let Some(maybe_character) = resolved_custom_buddy {
                    if apply_to_all {
                        self.buddies.controller.clear_all_sprite_overrides();
                    }
                    self.buddies
                        .controller
                        .set_active_custom_buddy(maybe_character);
                    self.persist_asset_selections_now();
                    self.persist_sessions_now();
                    self.reschedule_deadline_timer_if_sooner(cx);
                } else if apply_to_all && local_buddy_pack.is_none() {
                    let target_pack =
                        icon_pack.unwrap_or_else(|| self.buddies.controller.active_pack());
                    self.apply_icon_pack_to_all(target_pack, cx);
                } else if let Some(pack) = icon_pack {
                    self.set_active_icon_pack(pack, cx);
                }
                if let Some(visible) = show_inline_buddies {
                    self.set_show_inline_buddies(visible, cx);
                }
                if let Some(mode) = default_sidebar_mode {
                    self.set_default_sidebar_mode(mode, cx);
                }
                if reset_terminal_defaults {
                    self.reset_terminal_settings(cx);
                }
                if !terminal.is_empty() {
                    let mut effective_terminal = *terminal;
                    if effective_terminal.font_size_px.is_none()
                        && let Some(font_px) = terminal_font_size_px
                    {
                        effective_terminal.font_size_px = Some(font_px);
                    }
                    if let Err(err) = self.apply_terminal_settings_update(effective_terminal, cx) {
                        return (Err(ControlError::ExecutionFailed(err)), false);
                    }
                } else if let Some(font_px) = terminal_font_size_px {
                    self.set_terminal_font_size_px(font_px, None, cx);
                }
                if let Some(custom_id) = custom_ambient_id {
                    self.set_custom_ambient(&custom_id, cx);
                } else if let Some(preset) = ambient_preset {
                    self.set_ambient_preset(preset, cx);
                }
                if let Some(enabled) = dangerously_skip_permissions {
                    self.set_dangerously_skip_permissions(enabled, cx);
                }
                if let Some(enabled) = confirm_close_session {
                    self.set_confirm_close_session(enabled, cx);
                }
                if let Some(enabled) = debug_mode {
                    self.set_debug_mode(enabled, cx);
                }
                if !notifications.is_empty() {
                    self.apply_notification_settings_update(notifications, cx);
                }
                if !status_bar.is_empty() {
                    self.apply_status_bar_settings_update(status_bar, cx);
                }
                match speak_tab_mode {
                    Some(SpeakTabMode::Auto) => self.enable_context_tile(OwOAddonId::Speak, cx),
                    Some(mode) => self.set_speak_tab_mode(mode, None, cx),
                    None => {}
                }
                match control_tile_hidden {
                    Some(true) => self.disable_context_tile(OwOAddonId::Control, None, cx),
                    Some(false) => self.enable_context_tile(OwOAddonId::Control, cx),
                    None => {}
                }
                match local_buddy_pack {
                    Some(pack_id) if apply_to_all => self.apply_local_pack_to_all(&pack_id, cx),
                    Some(pack_id) => self.set_active_local_pack(&pack_id, cx),
                    None => {}
                }
                cx.notify();
                (
                    Ok(serialize_settings_state_payload(
                        &self.settings_state_snapshot(),
                    )),
                    true,
                )
            }
            ControlCommand::AddRemoteHost { config } => {
                let host_id = config.id.as_str().to_string();
                match self.add_remote_host(config, cx) {
                    Ok(()) => (Ok(control_ok_payload("host_id", &host_id)), true),
                    Err(message) => (Err(ControlError::ExecutionFailed(message)), false),
                }
            }
            ControlCommand::RemoveRemoteHost { host_id } => {
                match self.remove_remote_host(&host_id, cx) {
                    Ok(()) => (Ok(control_ok_payload("host_id", host_id.as_str())), true),
                    Err(message) => (Err(ControlError::ExecutionFailed(message)), false),
                }
            }
            ControlCommand::ManageAddon { addon, action } => {
                if let Some(busy) = self.addons_state.busy_action(addon) {
                    return (
                        Err(ControlError::ExecutionFailed(format!(
                            "{} is busy ({})",
                            addon.display_name(),
                            busy.busy_label()
                        ))),
                        false,
                    );
                }
                if self.sim_mode {
                    let installed = action == AddonLifecycleAction::Install;
                    self.addons_state.set_installed(addon, installed);
                    if addon == OwOAddonId::Control {
                        self.owo_cli_installed = installed;
                    }
                } else {
                    self.run_addon_lifecycle_action(addon, action, cx);
                }
                (Ok(control_ok_payload("started", action.slug())), true)
            }
            ControlCommand::ListTerminalThemes => (
                Ok(serialize_terminal_themes_payload(
                    self.app_settings.terminal.ansi_palette_preset,
                )),
                false,
            ),
            ControlCommand::ImportGhosttyConfig {
                path,
                content,
                dry_run,
            } => {
                let (source, update, report) =
                    match resolve_and_parse_ghostty_import(path.as_deref(), content.as_deref()) {
                        Ok(parsed) => parsed,
                        Err(err) => return (Err(err), false),
                    };
                if dry_run {
                    let mut preview = self.settings_state_snapshot();
                    preview.terminal.apply_update(&update);
                    preview.terminal = preview.terminal.sanitized();
                    preview.terminal_font_size_px = preview.terminal.font_size_px;
                    return (
                        Ok(serialize_ghostty_import_payload(
                            false, &source, &report, &preview,
                        )),
                        false,
                    );
                }
                if let Err(err) = self.apply_terminal_settings_update(update, cx) {
                    return (Err(ControlError::ExecutionFailed(err)), false);
                }
                (
                    Ok(serialize_ghostty_import_payload(
                        true,
                        &source,
                        &report,
                        &self.settings_state_snapshot(),
                    )),
                    true,
                )
            }
            ControlCommand::SendToast {
                kind,
                title,
                body,
                session_id,
                action,
                action_label,
            } => {
                if let Some(sid) = session_id
                    && self.runtime.controller().session(sid).is_none()
                {
                    return (
                        Err(ControlError::ExecutionFailed(format!(
                            "session {sid} does not exist"
                        ))),
                        false,
                    );
                }
                let mut request = ToastRequest::new(kind, title);
                if let Some(body_text) = body {
                    request = request.with_body(body_text);
                }
                if let Some(sid) = session_id {
                    request = request.with_session_id(sid);
                }
                if let Some(act) = action {
                    request = request.with_action(act.into_button(action_label.as_deref()));
                }
                let outcome = self.push_toast(request, cx);
                let created = outcome.toast_id.and_then(|id| self.toasts.get(id));
                let payload =
                    serialize_send_toast_payload(outcome, created, self.toasts.toasts().len());
                (Ok(payload), outcome.shown)
            }
            ControlCommand::DismissToasts { toast_id } => {
                let dismissed = match toast_id {
                    Some(id) => usize::from(self.toasts.dismiss(id)),
                    None => self.toasts.dismiss_all(),
                };
                if dismissed > 0 {
                    self.reschedule_deadline_timer(cx);
                    cx.notify();
                }
                (
                    Ok(serialize_dismiss_toasts_payload(
                        dismissed,
                        self.toasts.toasts().len(),
                    )),
                    dismissed > 0,
                )
            }
            ControlCommand::NavigateUi { target } => self.execute_sync_navigate_ui(target, cx),
            ControlCommand::ToggleDebugHud { open } => {
                if !self.app_settings.debug_mode {
                    return (
                        Err(ControlError::ExecutionFailed(
                            DEBUG_MODE_REQUIRED_ERROR.into(),
                        )),
                        false,
                    );
                }
                let next_open = open.unwrap_or(!self.debug_hud_open);
                self.set_debug_hud_open(next_open, cx);
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_debug_hud_toggle_payload(
                        self.app_settings.debug_mode,
                        self.debug_hud_open,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            ControlCommand::RunDebugBenchmark => {
                if !self.app_settings.debug_mode {
                    return (
                        Err(ControlError::ExecutionFailed(
                            DEBUG_MODE_REQUIRED_ERROR.into(),
                        )),
                        false,
                    );
                }
                let report = match run_ghostty_debug_benchmark_suite() {
                    Ok(report) => report,
                    Err(err) => {
                        self.debug_benchmark_running = false;
                        return (Err(ControlError::ExecutionFailed(err.to_string())), false);
                    }
                };
                let payload = report.to_json();
                self.debug_benchmark_running = false;
                self.debug_benchmark_report = Some(report);
                self.notify_panels(PanelDirtyMask::SHELL_CHROME, cx);
                (Ok(payload), true)
            }
            ControlCommand::CaptureScreenshot { .. } => (
                Err(ControlError::ExecutionFailed(
                    "capture_screenshot must run on the async control dispatcher".into(),
                )),
                false,
            ),
            ControlCommand::ListPanels => (
                Ok(serialize_panels_payload(
                    self.runtime.controller().panels(),
                    &self.registered_wasm_panels,
                    self.active_wasm_panel_id.as_deref(),
                )),
                false,
            ),
            ControlCommand::TogglePanel { slot } => {
                if slot == PanelSlot::Transcripts && !self.effective_speak_transcripts_enabled() {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "OwO Speak Dictation tab is unavailable (install OwO Speak or set speak_tab_mode = always)".into(),
                        )),
                        false,
                    );
                }
                match self.runtime.toggle_panel(slot) {
                    Ok(visible) => {
                        self.sync_right_drawer_side_effects(cx);
                        if slot == PanelSlot::Transcripts && visible {
                            self.refresh_speak_transcripts_inner(false, false, cx);
                            self.reschedule_deadline_timer_if_sooner(cx);
                        }
                        self.last_error = None;
                        let mut out = BTreeMap::new();
                        out.insert("slot".into(), JsonValue::String(slot.as_str().into()));
                        out.insert("visible".into(), JsonValue::Bool(visible));
                        out.insert(
                            "layout".into(),
                            serialize_layout_payload(self.runtime.controller()),
                        );
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::ResetLayout => match self.apply_reset_layout(cx) {
                Ok(layout) => (Ok(layout), true),
                Err(err) => (Err(err), false),
            },
            ControlCommand::CloseArtifact => {
                let had_active_artifact = self.artifact_panel.active_artifact().is_some();
                let ui_changed = had_active_artifact
                    || self.artifact_panel.error_message().is_some()
                    || self.remote_artifact_fetch.in_flight_label().is_some()
                    || self.active_wasm_panel_id.is_some();
                self.artifact_panel.close();
                if self.center_webview.close_artifact_tabs() {
                    self.notify_panels(
                        PanelDirtyMask::SIDEBAR
                            .union(PanelDirtyMask::TERMINAL)
                            .union(PanelDirtyMask::SHELL_CHROME),
                        cx,
                    );
                }
                self.remote_artifact_fetch.invalidate();
                self.sync_artifact_hot_reload_task(cx);
                self.active_wasm_panel_id = None;
                let mut out = BTreeMap::new();
                out.insert("closed".into(), JsonValue::Bool(true));
                out.insert(
                    "had_active_artifact".into(),
                    JsonValue::Bool(had_active_artifact),
                );
                (Ok(JsonValue::Object(out)), ui_changed)
            }
            ControlCommand::OpenArtifact { target, title } => {
                let resolved = match ArtifactResolver::route_open_target(&target) {
                    Ok(ArtifactOpenRoute::InApp(resolved)) => resolved,
                    Ok(ArtifactOpenRoute::DefaultBrowser(url)) => {
                        cx.open_url(&url);
                        return (
                            Ok(open_artifact_in_browser_response(target, title, url)),
                            false,
                        );
                    }
                    Err(err) => return (Err(ControlError::Artifact(err)), false),
                };
                let kind = resolved.kind();
                let display_title = title.clone().unwrap_or_else(|| resolved.display_label());
                let center_artifact_path =
                    match (resolved.root_dir(), resolved.entry_relative_path()) {
                        (Some(root), Some(entry)) => Some(root.join(entry)),
                        _ => None,
                    };
                // Open Artifact BEFORE flipping panel visibility so failures leave layout unchanged (`PROG-064`).
                self.remote_artifact_fetch.invalidate();
                if let Err(err) = self.artifact_panel.open_artifact(resolved) {
                    self.artifact_panel.set_error(err.to_string());
                    return (Err(ControlError::Core(err)), true);
                }
                if let Some(local_html) = center_artifact_path {
                    let _ = self
                        .center_webview
                        .open_local_artifact(local_html, display_title.clone());
                }
                self.sync_artifact_hot_reload_task(cx);
                self.artifact_panel.set_custom_title(title);
                if let Err(err) = self.runtime.set_panel_visible(PanelSlot::Artifact, true) {
                    return (Err(ControlError::Core(err)), true);
                }
                self.sync_right_drawer_side_effects(cx);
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
            ControlCommand::OpenUiSurface { target } => {
                match self.open_ui_webview_session(target.clone(), None, cx) {
                    Ok((session_id, created)) => (
                        Ok(open_ui_surface_response(
                            session_id,
                            created,
                            &target,
                            self.center_webview.active_view(),
                        )),
                        true,
                    ),
                    Err(err) => (Err(ControlError::Core(err)), true),
                }
            }
            ControlCommand::OpenSuite {
                suite,
                workspace,
                folder_name,
            } => match self.open_suite_inner(&suite, workspace, folder_name, None, cx) {
                Ok(outcome) => (Ok(owo_mux_core::open_suite_response(&outcome)), true),
                Err(CoreError::InvalidConfig { message, .. }) => (
                    Err(ControlError::InvalidParams {
                        tool: "open_suite".into(),
                        message,
                    }),
                    true,
                ),
                Err(err) => (Err(ControlError::Core(err)), true),
            },
            ControlCommand::CloseUiSurface { surface, all } => {
                let target_ids: Vec<SessionId> = self
                    .runtime
                    .controller()
                    .sessions()
                    .iter()
                    .filter(|session| {
                        session.webview.as_ref().is_some_and(|target| {
                            all || surface
                                .as_deref()
                                .is_some_and(|slug| target.surface.as_str() == slug)
                        })
                    })
                    .map(|session| session.id)
                    .collect();
                let mut closed_count: u64 = 0;
                for session_id in target_ids {
                    if let Err(err) = self.close_session_inner(session_id, None, false, cx) {
                        return (Err(ControlError::Core(err)), closed_count > 0);
                    }
                    closed_count += 1;
                }
                let mut hidden = false;
                if all {
                    let had_artifact_panel = self.artifact_panel.active_artifact().is_some();
                    let closed_artifact_tabs = self.center_webview.close_artifact_tabs();
                    self.artifact_panel.close();
                    self.remote_artifact_fetch.invalidate();
                    self.sync_artifact_hot_reload_task(cx);
                    let had_wasm_panel = self.active_wasm_panel_id.take().is_some();
                    if had_artifact_panel || closed_artifact_tabs || had_wasm_panel {
                        closed_count += 1;
                    }
                    let secondary_windows: Vec<AnyWindowHandle> = cx
                        .windows()
                        .into_iter()
                        .filter(|handle| *handle != self.window_handle)
                        .collect();
                    for handle in secondary_windows {
                        if handle
                            .update(cx, |_, window, _| window.remove_window())
                            .is_ok()
                        {
                            closed_count += 1;
                        }
                    }
                    // Hide the main GPUI window via native App::hide() instead of remove_window()
                    // so lib.rs's on_window_closed hook never invokes cx.quit().
                    if cx.windows().contains(&self.window_handle) {
                        cx.hide();
                        closed_count += 1;
                        hidden = true;
                    }
                } else if closed_count > 0 {
                    self.pending_terminal_focus = true;
                }
                let ui_changed = closed_count > 0 || hidden;
                if ui_changed {
                    self.notify_panels(
                        PanelDirtyMask::SIDEBAR
                            .union(PanelDirtyMask::TERMINAL)
                            .union(PanelDirtyMask::SHELL_CHROME),
                        cx,
                    );
                }
                let mut out = BTreeMap::new();
                out.insert(
                    "closed_count".into(),
                    JsonValue::Integer(i64::try_from(closed_count).unwrap_or(i64::MAX)),
                );
                out.insert("hidden".into(), JsonValue::Bool(hidden));
                (Ok(JsonValue::Object(out)), ui_changed)
            }
            ControlCommand::BrowserNavigate { url, title } => {
                match self.browser_navigate_url(url, title, cx) {
                    Ok(payload) => (Ok(payload), true),
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::BrowserReload => {
                if self.center_webview.is_terminal() {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "no active browser session".into(),
                        )),
                        false,
                    );
                }
                match self.center_webview.reload() {
                    Ok(()) => {
                        let mut out = BTreeMap::new();
                        out.insert("ok".into(), JsonValue::Bool(true));
                        out.insert("reloaded".into(), JsonValue::Bool(true));
                        if let Some(url) = self.center_webview.active_browser_url() {
                            out.insert("url".into(), JsonValue::String(url.to_string()));
                        }
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::BrowserBack => match self.center_webview.browser_back() {
                Ok(payload) => (Ok(payload), true),
                Err(err) => (Err(ControlError::Core(err)), false),
            },
            ControlCommand::BrowserForward => match self.center_webview.browser_forward() {
                Ok(payload) => (Ok(payload), true),
                Err(err) => (Err(ControlError::Core(err)), false),
            },
            ControlCommand::BrowserConsoleLogs { level, clear } => (
                Ok(self
                    .center_webview
                    .browser_console_logs(level.as_deref(), clear)),
                false,
            ),
            ControlCommand::BrowserNetworkLog { clear } => {
                (Ok(self.center_webview.browser_network_log(clear)), false)
            }
            ControlCommand::BrowserClick { .. }
            | ControlCommand::BrowserType { .. }
            | ControlCommand::BrowserKey { .. }
            | ControlCommand::BrowserScroll { .. }
            | ControlCommand::BrowserScreenshot { .. }
            | ControlCommand::BrowserDomSnapshot { .. }
            | ControlCommand::BrowserEvalJs { .. } => (
                Err(ControlError::ExecutionFailed(
                    "async browser command routed unexpectedly to sync handler".into(),
                )),
                false,
            ),
            ControlCommand::CloseCenterView => {
                let had_active_view = match self.center_webview.active_view().webview_session_id() {
                    Some(session_id) => {
                        if let Err(err) = self.close_session_inner(session_id, None, false, cx) {
                            return (Err(ControlError::Core(err)), true);
                        }
                        true
                    }
                    None => {
                        self.center_webview.close_active_tab()
                            || self.center_webview.show_terminal()
                    }
                };
                self.pending_terminal_focus = true;
                self.notify_panels(
                    PanelDirtyMask::SIDEBAR
                        .union(PanelDirtyMask::TERMINAL)
                        .union(PanelDirtyMask::SHELL_CHROME),
                    cx,
                );
                let mut out = BTreeMap::new();
                out.insert("closed".into(), JsonValue::Bool(true));
                out.insert("had_active_view".into(), JsonValue::Bool(had_active_view));
                out.insert(
                    "center_view".into(),
                    self.center_webview.active_view().to_json(),
                );
                (Ok(JsonValue::Object(out)), had_active_view)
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
                if open {
                    self.remote_artifact_fetch.invalidate();
                    if let Err(err) = self.artifact_panel.open_artifact(resolved) {
                        self.artifact_panel.set_error(err.to_string());
                        return (Err(ControlError::Core(err)), true);
                    }
                    self.sync_artifact_hot_reload_task(cx);
                    self.artifact_panel
                        .set_custom_title(Some(display_title.clone()));
                    if let Err(err) = self.runtime.set_panel_visible(PanelSlot::Artifact, true) {
                        return (Err(ControlError::Core(err)), true);
                    }
                    self.sync_right_drawer_side_effects(cx);
                    self.active_wasm_panel_id = Some(id.clone());
                }
                self.registered_wasm_panels.insert(
                    id.clone(),
                    RegisteredWasmPanel {
                        id: id.clone(),
                        title: display_title.clone(),
                        path: path.clone(),
                    },
                );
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
                    self.remote_artifact_fetch.invalidate();
                    if let Err(err) = self.artifact_panel.open_artifact(re_resolved) {
                        self.artifact_panel.set_error(err.to_string());
                        return (Err(ControlError::Core(err)), true);
                    }
                    self.sync_artifact_hot_reload_task(cx);
                    self.artifact_panel.set_custom_title(Some(registered.title));
                    if let Err(err) = self.runtime.set_panel_visible(PanelSlot::Artifact, true) {
                        return (Err(ControlError::Core(err)), true);
                    }
                    self.sync_right_drawer_side_effects(cx);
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
                let result = apply_layout_to_runtime(
                    &mut self.runtime,
                    preset,
                    sidebar,
                    buddies_sliver,
                    tickets,
                    artifact,
                );
                if result.is_ok() {
                    self.sync_right_drawer_side_effects(cx);
                    if let Some(layout_preset) = preset {
                        let target_mode = sidebar_mode_for_layout_preset(layout_preset);
                        self.set_sidebar_mode(target_mode, cx);
                    }
                }
                let changed = result.is_ok();
                (result, changed)
            }
            ControlCommand::SetTheme {
                preset,
                custom_palette_id,
                overrides,
            } => {
                if let Some(custom_id) = custom_palette_id {
                    let Some(palette) = self.assets.palette(&custom_id).cloned() else {
                        return (
                            Err(ControlError::InvalidParams {
                                tool: "set_theme".into(),
                                message: format!(
                                    "unknown theme preset `{custom_id}` (expected owo-brass, midnight, nord, gruvbox, catppuccin, tokyo_night, monochrome_dark, slate-light, monochrome_light, or a saved custom palette id)"
                                ),
                            }),
                            false,
                        );
                    };
                    self.custom_palette_id = Some(custom_id.clone());
                    self.theme_colors = palette
                        .colors
                        .with_attention_color(self.app_settings.attention_color)
                        .with_overrides(&overrides);
                    self.clear_all_shaped_row_caches(cx);
                    self.persist_asset_selections_now();
                    cx.notify();
                    let mut out = BTreeMap::new();
                    out.insert("preset".into(), JsonValue::String(custom_id));
                    out.insert("is_custom".into(), JsonValue::Bool(true));
                    out.insert("colors".into(), self.theme_colors.to_json());
                    (Ok(JsonValue::Object(out)), true)
                } else {
                    let changed = self.apply_theme_update(preset, None, Some(&overrides), cx);
                    let mut out = BTreeMap::new();
                    out.insert(
                        "preset".into(),
                        JsonValue::String(
                            self.custom_palette_id
                                .clone()
                                .unwrap_or_else(|| self.theme_preset.as_str().into()),
                        ),
                    );
                    out.insert(
                        "is_custom".into(),
                        JsonValue::Bool(self.custom_palette_id.is_some()),
                    );
                    out.insert("colors".into(), self.theme_colors.to_json());
                    (Ok(JsonValue::Object(out)), changed)
                }
            }
            ControlCommand::CreatePalette { palette, activate } => {
                match self.assets.stage_palette(palette) {
                    Ok((saved, change)) => {
                        self.enqueue_asset_change(change);
                        if activate || self.custom_palette_id.as_deref() == Some(saved.id.as_str())
                        {
                            self.set_custom_palette(&saved.id, cx);
                        } else {
                            cx.notify();
                        }
                        let mut out = BTreeMap::new();
                        out.insert("palette".into(), saved.to_json());
                        out.insert("activated".into(), JsonValue::Bool(activate));
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Asset(err)), false),
                }
            }
            ControlCommand::ListPalettes => (
                Ok(serialize_palettes_list_payload(
                    &self.assets,
                    self.theme_preset,
                    self.custom_palette_id.as_deref(),
                )),
                false,
            ),
            ControlCommand::DeletePalette { id } => match self.assets.stage_palette_removal(&id) {
                Ok((removed, change)) => {
                    self.enqueue_asset_change(change);
                    let mut reset_to_builtin = false;
                    if self.custom_palette_id.as_deref() == Some(id.as_str()) {
                        self.custom_palette_id = None;
                        self.theme_colors = ThemeColors::resolve(
                            self.theme_preset,
                            self.app_settings.attention_color,
                        );
                        self.clear_all_shaped_row_caches(cx);
                        self.persist_asset_selections_now();
                        reset_to_builtin = true;
                    }
                    cx.notify();
                    let mut out = BTreeMap::new();
                    out.insert("deleted".into(), JsonValue::String(removed.id));
                    out.insert("reset_to_builtin".into(), JsonValue::Bool(reset_to_builtin));
                    (Ok(JsonValue::Object(out)), true)
                }
                Err(err) => (Err(ControlError::Asset(err)), false),
            },
            ControlCommand::CreateAmbient { spec, activate } => {
                match self.assets.stage_ambient(spec) {
                    Ok((saved, change)) => {
                        self.enqueue_asset_change(change);
                        if activate {
                            let _ = self.set_ambient_visible(true, cx);
                            self.set_custom_ambient(&saved.id, cx);
                        } else if self.ambient_sliver.custom_ambient_id() == Some(saved.id.as_str())
                        {
                            self.ambient_sliver
                                .set_custom_ambient(Arc::new(saved.clone()));
                            self.push_ambient_webview_snapshot_if_active();
                            cx.notify();
                        } else {
                            self.push_ambient_webview_snapshot_if_active();
                            cx.notify();
                        }
                        let mut out = BTreeMap::new();
                        out.insert("ambient".into(), saved.to_json());
                        out.insert("activated".into(), JsonValue::Bool(activate));
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Asset(err)), false),
                }
            }
            ControlCommand::ListAmbients => (
                Ok(serialize_ambients_list_payload(
                    &self.assets,
                    self.ambient_sliver.preset(),
                    self.ambient_sliver.custom_ambient_id(),
                )),
                false,
            ),
            ControlCommand::DeleteAmbient { id } => {
                match self.delete_custom_ambient_inner(&id, cx) {
                    Ok((removed, reset_to_builtin)) => {
                        let mut out = BTreeMap::new();
                        out.insert("deleted".into(), JsonValue::String(removed.id));
                        out.insert("reset_to_builtin".into(), JsonValue::Bool(reset_to_builtin));
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Asset(err)), false),
                }
            }
            ControlCommand::CreateBuddySprite {
                id,
                label,
                description,
                states,
                session_id,
                apply_to_all,
            } => {
                if let Some(sid) = session_id
                    && self.runtime.controller().session(sid).is_none()
                {
                    return (
                        Err(ControlError::Core(CoreError::UnknownSession(sid))),
                        false,
                    );
                }
                for inputs in states.values() {
                    for input in inputs {
                        if let owo_mux_core::CustomBuddyFrameInput::Png { bytes } = input
                            && let Err(reason) = decode_custom_buddy_png(bytes)
                        {
                            return (
                                Err(ControlError::Asset(owo_mux_core::AssetError::Validation {
                                    category: owo_mux_core::AssetCategory::Buddy,
                                    message: format!("invalid PNG frame: {reason}"),
                                })),
                                false,
                            );
                        }
                    }
                }
                match self
                    .assets
                    .stage_buddy_sprite(&id, label, description, states)
                {
                    Ok((saved, change)) => {
                        self.enqueue_asset_change(change);
                        match saved.to_character(decode_custom_buddy_png) {
                            Ok(character) => {
                                self.custom_buddy_characters
                                    .insert(saved.id.clone(), Arc::clone(&character));
                                self.buddies
                                    .controller
                                    .refresh_custom_buddy(Arc::clone(&character));
                                if apply_to_all {
                                    self.buddies.controller.clear_all_sprite_overrides();
                                    self.buddies
                                        .controller
                                        .set_active_custom_buddy(Some(Arc::clone(&character)));
                                    self.persist_asset_selections_now();
                                    self.persist_sessions_now();
                                } else if let Some(sid) = session_id {
                                    self.buddies
                                        .controller
                                        .set_custom_character_override(sid, character);
                                    self.persist_sessions_now();
                                }
                                self.reschedule_deadline_timer_if_sooner(cx);
                                cx.notify();
                                let mut out = BTreeMap::new();
                                out.insert("buddy".into(), saved.summary_to_json());
                                out.insert("applied_to_all".into(), JsonValue::Bool(apply_to_all));
                                if let Some(sid) = session_id {
                                    out.insert("session_id".into(), session_id_to_json(sid));
                                }
                                (Ok(JsonValue::Object(out)), true)
                            }
                            Err(err) => (Err(ControlError::Asset(err)), false),
                        }
                    }
                    Err(err) => (Err(ControlError::Asset(err)), false),
                }
            }
            ControlCommand::ListBuddySprites => (
                Ok(serialize_buddy_sprites_list_payload(
                    &self.assets,
                    self.buddies.controller.active_custom_buddy_id(),
                )),
                false,
            ),
            ControlCommand::DeleteBuddySprite { id } => {
                match self.assets.stage_buddy_sprite_removal(&id) {
                    Ok((removed, change)) => {
                        self.enqueue_asset_change(change);
                        self.custom_buddy_characters.remove(&id);
                        let cleared = self.buddies.controller.clear_custom_buddy_by_id(&id);
                        if cleared {
                            self.persist_asset_selections_now();
                            self.persist_sessions_now();
                        }
                        self.reschedule_deadline_timer_if_sooner(cx);
                        cx.notify();
                        let mut out = BTreeMap::new();
                        out.insert("deleted".into(), JsonValue::String(removed.id));
                        out.insert("cleared_references".into(), JsonValue::Bool(cleared));
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Asset(err)), false),
                }
            }
            ControlCommand::GetKeepAliveStatus => {
                let controller = self.runtime.controller();
                let summary = self
                    .keep_alive
                    .summary(controller.hosts(), controller.sessions());
                (
                    Ok(serialize_keep_alive_payload(
                        &summary,
                        false,
                        self.keep_alive_error.as_deref(),
                    )),
                    false,
                )
            }
            ControlCommand::ToggleKeepAlive => (self.apply_keep_alive_toggle(cx), true),
            ControlCommand::RequestLidSleepApproval => {
                self.request_lid_sleep_approval(cx);
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert(
                    "state".into(),
                    JsonValue::String(format!("{:?}", self.lid_sleep.state)),
                );
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::SetBuddySprite { session_id, sprite } => match sprite {
                BuddySpriteCommand::CustomBuddy { id } => {
                    if self.runtime.controller().session(session_id).is_none() {
                        return (
                            Err(ControlError::Core(CoreError::UnknownSession(session_id))),
                            false,
                        );
                    }
                    let Some(character) = self.resolve_custom_or_pack_character(&id) else {
                        return (
                            Err(ControlError::Asset(owo_mux_core::AssetError::NotFound {
                                category: owo_mux_core::AssetCategory::Buddy,
                                id,
                            })),
                            false,
                        );
                    };
                    self.buddies
                        .controller
                        .set_custom_character_override(session_id, character);
                    self.persist_sessions_now();
                    self.reschedule_deadline_timer_if_sooner(cx);
                    let mut out = BTreeMap::new();
                    out.insert("session_id".into(), session_id_to_json(session_id));
                    out.insert("mode".into(), JsonValue::String("custom_buddy".into()));
                    out.insert("custom_buddy_id".into(), JsonValue::String(id));
                    (Ok(JsonValue::Object(out)), true)
                }
                other => {
                    let result = apply_buddy_sprite_command(
                        self.runtime.controller(),
                        &mut self.buddies.controller,
                        session_id,
                        other,
                    );
                    let changed = result.is_ok();
                    if changed {
                        self.persist_sessions_now();
                    }
                    (result, changed)
                }
            },
            ControlCommand::SetBuddyNote { session_id, note } => {
                let result = apply_buddy_note_command(
                    self.runtime.controller(),
                    &mut self.buddies.controller,
                    session_id,
                    note,
                );
                let changed = result.is_ok();
                if changed {
                    self.persist_sessions_now();
                }
                (result, changed)
            }
            ControlCommand::ListSessions { host_id, status } => {
                let mut payload = execute_list_sessions(
                    self.runtime.controller(),
                    &self.buddies.controller,
                    self.elapsed_ms(),
                    host_id.as_ref(),
                    status,
                );
                let backend = self.runtime.session_backend();
                attach_tmux_pane_ids_to_session_list(&mut payload, |session_id| {
                    backend.session_tmux_pane_id(session_id)
                });
                (Ok(payload), false)
            }
            ControlCommand::GetSessionStatus { session_id } => {
                let result = execute_get_session_status(
                    self.runtime.controller(),
                    &self.buddies.controller,
                    self.elapsed_ms(),
                    session_id,
                )
                .map(|mut payload| {
                    let pane_id = self
                        .runtime
                        .session_backend()
                        .session_tmux_pane_id(session_id);
                    attach_tmux_pane_id_to_session_object(&mut payload, pane_id);
                    payload
                });
                (result, false)
            }
            ControlCommand::RegisterExternalAppSession {
                title,
                bundle_id,
                app_name,
                pid,
                surface,
                window_key,
                folder,
                adopt_session_id,
            } => {
                let target = match ExternalAppTarget::new_with_surface(
                    bundle_id, app_name, pid, surface, None,
                )
                .and_then(|target| target.with_window_key(window_key))
                {
                    Ok(valid) => valid,
                    Err(err) => {
                        return (
                            Err(ControlError::InvalidParams {
                                tool: "register_external_app_session".into(),
                                message: err.to_string(),
                            }),
                            false,
                        );
                    }
                };
                let (result, adopted) = match adopt_session_id {
                    Some(target_id) => (
                        self.runtime.adopt_external_app_session(
                            target_id,
                            title,
                            target,
                            folder.as_deref(),
                        ),
                        true,
                    ),
                    None => (
                        self.runtime.register_external_app_session(
                            title,
                            target,
                            folder.as_deref(),
                        ),
                        false,
                    ),
                };
                match result {
                    Ok(session_id) => {
                        self.sync_stage_rect_sessions();
                        if adopted {
                            self.persist_sessions_now();
                            self.notify_panels(
                                PanelDirtyMask::SIDEBAR
                                    .union(PanelDirtyMask::TERMINAL)
                                    .union(PanelDirtyMask::SHELL_CHROME),
                                cx,
                            );
                        }
                        self.reschedule_deadline_timer(cx);
                        let mut out = BTreeMap::new();
                        out.insert("session_id".into(), session_id_to_json(session_id));
                        out.insert("adopted".into(), JsonValue::Bool(adopted));
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::ReleaseExternalAppSession { session_id } => {
                match self.runtime.release_external_app_session(session_id) {
                    Ok(outcome) => {
                        self.sync_stage_rect_sessions();
                        if outcome.released {
                            self.persist_sessions_now();
                            self.notify_panels(
                                PanelDirtyMask::SIDEBAR
                                    .union(PanelDirtyMask::TERMINAL)
                                    .union(PanelDirtyMask::SHELL_CHROME),
                                cx,
                            );
                        }
                        self.reschedule_deadline_timer(cx);
                        let mut out = BTreeMap::new();
                        out.insert("session_id".into(), session_id_to_json(outcome.session_id));
                        out.insert("released".into(), JsonValue::Bool(outcome.released));
                        out.insert("closed".into(), JsonValue::Bool(outcome.closed));
                        (Ok(JsonValue::Object(out)), outcome.released)
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::SetSessionStatus {
                session_id,
                status,
                subtitle,
                indicator,
            } => {
                self.runtime.set_timestamp_ms(self.elapsed_ms());
                if let Err(err) = self.runtime.set_session_status_with_options(
                    session_id,
                    status,
                    subtitle.as_deref(),
                    indicator,
                ) {
                    return (Err(ControlError::Core(err)), false);
                }
                self.sync_stage_rect_sessions();
                self.sync_terminal_bridge(self.elapsed_ms());
                self.reschedule_deadline_timer(cx);
                let result = execute_get_session_status(
                    self.runtime.controller(),
                    &self.buddies.controller,
                    self.elapsed_ms(),
                    session_id,
                );
                (result, true)
            }
            ControlCommand::GetSessionStageRect { session_id } => {
                if self.runtime.controller().session(session_id).is_none() {
                    return (
                        Err(ControlError::Core(CoreError::UnknownSession(session_id))),
                        false,
                    );
                }
                self.sync_stage_rect_sessions();
                let frontmost = macos_window::query_frontmost_application();
                self.stage_rect_hub.update_frontmost(frontmost);
                let Some(snapshot) = self.stage_rect_hub.snapshot(session_id) else {
                    return (
                        Err(ControlError::Core(CoreError::UnknownSession(session_id))),
                        false,
                    );
                };
                (Ok(snapshot.to_json()), false)
            }
            ControlCommand::ListConfiguredApps => {
                if !self.sim_mode {
                    match load_default_configured_mux_apps() {
                        Ok(apps) => {
                            if apps != self.configured_apps {
                                self.configured_apps = apps;
                                self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
                            }
                        }
                        Err(err) => return (Err(ControlError::Core(err)), false),
                    }
                }
                (
                    Ok(serialize_configured_apps_payload(&self.configured_apps)),
                    false,
                )
            }
            ControlCommand::LaunchConfiguredApp { app_id } => {
                if !self.sim_mode {
                    match load_default_configured_mux_apps() {
                        Ok(apps) => {
                            if apps != self.configured_apps {
                                self.configured_apps = apps;
                                self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
                            }
                        }
                        Err(err) => return (Err(ControlError::Core(err)), false),
                    }
                }
                match self.launch_or_focus_configured_app(&app_id, None, cx) {
                    Ok((session_id, launched, dock)) => (
                        Ok(serialize_launch_configured_app_payload(
                            &app_id, session_id, launched, dock,
                        )),
                        true,
                    ),
                    Err(err) => (Err(err), false),
                }
            }
            ControlCommand::ListPresets => {
                let Some(dir) = default_workspace_presets_dir() else {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "cannot resolve ~/.config/owo/workspaces directory".into(),
                        )),
                        false,
                    );
                };
                match list_workspace_presets(&dir) {
                    Ok(presets) => (Ok(serialize_presets_list_payload(&presets)), false),
                    Err(err) => (Err(ControlError::ExecutionFailed(err.to_string())), false),
                }
            }
            ControlCommand::LaunchPreset { slug } => {
                match self.launch_workspace_preset(&slug, cx) {
                    Ok((created_folders, created_sessions, skipped_sessions)) => {
                        let changed = !created_folders.is_empty() || !created_sessions.is_empty();
                        (
                            Ok(serialize_launch_preset_payload(
                                &slug,
                                &created_folders,
                                &created_sessions,
                                skipped_sessions,
                            )),
                            changed,
                        )
                    }
                    Err(err) => (Err(err), false),
                }
            }
            ControlCommand::SavePreset { slug, label } => {
                match self.save_current_workspace_preset(&slug, label.as_deref()) {
                    Ok((preset, path)) => {
                        self.refresh_app_menus(cx);
                        self.refresh_open_session_tracker();
                        (
                            Ok(serialize_save_preset_payload(&preset, Some(&path))),
                            false,
                        )
                    }
                    Err(err) => (Err(err), false),
                }
            }
            ControlCommand::FocusSession { target, activate } => {
                let resolved_id = match target {
                    FocusTarget::SessionId(session_id) => {
                        if self.runtime.controller().session(session_id).is_none() {
                            return (
                                Err(ControlError::Core(CoreError::UnknownSession(session_id))),
                                false,
                            );
                        }
                        session_id
                    }
                    FocusTarget::Index(one_based_index) => {
                        let sessions = self.runtime.controller().sessions();
                        let Some(session) = one_based_index
                            .checked_sub(1)
                            .and_then(|idx| sessions.get(idx))
                        else {
                            return (
                                Err(ControlError::Core(CoreError::SessionIndexOutOfRange {
                                    index: one_based_index,
                                    count: sessions.len(),
                                })),
                                false,
                            );
                        };
                        session.id
                    }
                };
                let external_app = self
                    .runtime
                    .controller()
                    .session(resolved_id)
                    .and_then(|session| session.external_app.as_ref());
                let surface_target = external_app.and_then(|ext| ext.surface.clone());
                let is_native_external_app =
                    external_app.is_some_and(|ext| !ext.is_headless_surface());
                if activate
                    && !is_native_external_app
                    && let Err(err) = self.ensure_window_activatable(cx)
                {
                    return (Err(err), false);
                }
                let previous_active = self.runtime.controller().active_session_id();
                self.runtime.set_timestamp_ms(self.elapsed_ms());
                if let Err(err) = self.runtime.focus_session(resolved_id) {
                    return (Err(ControlError::Core(err)), false);
                }
                if let Some(surface_target) = surface_target {
                    self.pending_terminal_focus = true;
                    self.center_terminal_pane
                        .update(cx, |pane, _| pane.selection.clear());
                    let active_id = match self.open_external_app_surface_target(
                        resolved_id,
                        surface_target,
                        None,
                        cx,
                    ) {
                        Ok(id) => id,
                        Err(err) => {
                            self.finish_session_focus_change(
                                previous_active != Some(resolved_id),
                                None,
                                false,
                                cx,
                            );
                            self.set_last_error("cockpit.control", err.to_string());
                            return (Err(ControlError::Core(err)), true);
                        }
                    };
                    if activate && let Err(err) = self.activate_foreground_window(cx) {
                        return (Err(err), true);
                    }
                    let mut out = BTreeMap::new();
                    out.insert("focused".into(), JsonValue::Bool(true));
                    out.insert("active_session_id".into(), session_id_to_json(active_id));
                    out.insert("activated".into(), JsonValue::Bool(activate));
                    return (Ok(JsonValue::Object(out)), true);
                }
                let transition = self.finish_control_focus_transition(
                    previous_active != Some(resolved_id),
                    activate,
                    cx,
                );
                transition
                    .map(|()| {
                        let mut out = BTreeMap::new();
                        out.insert("focused".into(), JsonValue::Bool(true));
                        out.insert("active_session_id".into(), session_id_to_json(resolved_id));
                        out.insert("activated".into(), JsonValue::Bool(activate));
                        JsonValue::Object(out)
                    })
                    .map_or_else(|err| (Err(err), true), |payload| (Ok(payload), true))
            }
            ControlCommand::CycleSession {
                direction,
                activate,
            } => {
                if self.runtime.controller().sessions().is_empty() {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "no sessions open to cycle".into(),
                        )),
                        false,
                    );
                }
                if activate && let Err(err) = self.ensure_window_activatable(cx) {
                    return (Err(err), false);
                }
                let previous_active = self.runtime.controller().active_session_id();
                self.runtime.set_timestamp_ms(self.elapsed_ms());
                let focused_id = match direction {
                    CycleDirection::Next => self.runtime.focus_next_session(),
                    CycleDirection::Prev => self.runtime.focus_previous_session(),
                };
                let Some(focused_id) = focused_id else {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "no sessions open to cycle".into(),
                        )),
                        false,
                    );
                };
                if let Err(err) = self.finish_control_focus_transition(
                    previous_active != Some(focused_id),
                    activate,
                    cx,
                ) {
                    return (Err(err), true);
                }
                let payload = serialize_cycle_result(
                    self.runtime.controller(),
                    &self.buddies.controller,
                    self.elapsed_ms(),
                    direction,
                    focused_id,
                    activate,
                );
                (Ok(payload), true)
            }
            ControlCommand::FocusNextAttention { activate } => {
                let has_attention = self
                    .runtime
                    .controller()
                    .sessions()
                    .iter()
                    .any(|session| session.status == SessionStatus::NeedsAttention);
                if !has_attention {
                    return (
                        Ok(serialize_attention_result(
                            self.runtime.controller(),
                            &self.buddies.controller,
                            self.elapsed_ms(),
                            None,
                            false,
                        )),
                        false,
                    );
                }
                if activate && let Err(err) = self.ensure_window_activatable(cx) {
                    return (Err(err), false);
                }
                let previous_active = self.runtime.controller().active_session_id();
                self.runtime.set_timestamp_ms(self.elapsed_ms());
                let mut focused_id = self.runtime.focus_next_attention_session();
                if let Some(id) = focused_id {
                    if let Some(surface_target) = self
                        .runtime
                        .controller()
                        .session(id)
                        .and_then(|session| session.external_app.as_ref())
                        .and_then(|ext| ext.surface.clone())
                    {
                        self.pending_terminal_focus = true;
                        self.center_terminal_pane
                            .update(cx, |pane, _| pane.selection.clear());
                        match self.open_external_app_surface_target(id, surface_target, None, cx) {
                            Ok(active_id) => {
                                focused_id = Some(active_id);
                                if activate && let Err(err) = self.activate_foreground_window(cx) {
                                    return (Err(err), true);
                                }
                            }
                            Err(err) => {
                                self.finish_session_focus_change(
                                    previous_active != Some(id),
                                    None,
                                    false,
                                    cx,
                                );
                                self.set_last_error("cockpit.control", err.to_string());
                                return (Err(ControlError::Core(err)), true);
                            }
                        }
                    } else if let Err(err) = self.finish_control_focus_transition(
                        previous_active != Some(id),
                        activate,
                        cx,
                    ) {
                        return (Err(err), true);
                    }
                }
                let payload = serialize_attention_result(
                    self.runtime.controller(),
                    &self.buddies.controller,
                    self.elapsed_ms(),
                    focused_id,
                    activate,
                );
                (Ok(payload), focused_id.is_some())
            }
            ControlCommand::Activate => {
                if let Err(err) = self.activate_foreground_window(cx) {
                    return (Err(err), false);
                }
                self.pending_terminal_focus = true;
                let mut out = BTreeMap::new();
                out.insert("activated".into(), JsonValue::Bool(true));
                out.insert(
                    "active_session_id".into(),
                    match self.runtime.controller().active_session_id() {
                        Some(id) => session_id_to_json(id),
                        None => JsonValue::Null,
                    },
                );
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
            ControlCommand::SetTicketFilter { filter } => {
                self.apply_ticket_filter(filter, cx);
                (
                    Ok(serialize_tickets_state_payload(
                        &self.build_tickets_state_snapshot(),
                    )),
                    true,
                )
            }
            ControlCommand::FocusTicket {
                ticket_id,
                activate,
            } => {
                let has_linked = self
                    .runtime
                    .controller()
                    .linked_sessions_by_ticket()
                    .contains_key(&ticket_id);
                if !has_linked {
                    return (
                        Err(ControlError::Core(CoreError::UnknownTicket(ticket_id))),
                        false,
                    );
                }
                if activate && let Err(err) = self.ensure_window_activatable(cx) {
                    return (Err(err), false);
                }
                let previous_active = self.runtime.controller().active_session_id();
                self.runtime.set_timestamp_ms(self.elapsed_ms());
                match self.runtime.focus_ticket_session(&ticket_id) {
                    Ok(target_id) => {
                        self.tickets.status_error = None;
                        self.finish_control_focus_transition(
                            previous_active != Some(target_id),
                            activate,
                            cx,
                        )
                        .map(|()| {
                            let mut out = BTreeMap::new();
                            out.insert("focused".into(), JsonValue::Bool(true));
                            out.insert(
                                "ticket_id".into(),
                                JsonValue::String(ticket_id.as_str().into()),
                            );
                            out.insert("active_session_id".into(), session_id_to_json(target_id));
                            out.insert("activated".into(), JsonValue::Bool(activate));
                            JsonValue::Object(out)
                        })
                        .map_or_else(|err| (Err(err), true), |payload| (Ok(payload), true))
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::OpenTicketLauncher { ticket_id } => {
                if self
                    .tickets
                    .dispatch_launcher
                    .as_ref()
                    .is_some_and(|launcher| launcher.launching)
                {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "dispatch launcher is currently launching".into(),
                        )),
                        false,
                    );
                }
                if let Some(&existing_session) = self
                    .runtime
                    .controller()
                    .linked_sessions_by_ticket()
                    .get(&ticket_id)
                {
                    return (
                        Err(ControlError::ExecutionFailed(format!(
                            "ticket {ticket_id} is already linked to active {existing_session}"
                        ))),
                        false,
                    );
                }
                let Some(record) = self
                    .tickets
                    .records
                    .iter()
                    .find(|candidate| candidate.id == ticket_id && candidate.is_open)
                    .cloned()
                else {
                    return (
                        Err(ControlError::Core(CoreError::UnknownTicket(ticket_id))),
                        false,
                    );
                };
                if let Err(err) = self.runtime.set_panel_visible(PanelSlot::Tickets, true) {
                    return (Err(ControlError::Core(err)), false);
                }
                self.sync_right_drawer_side_effects(cx);
                self.tickets
                    .open_dispatch_launcher(record, self.runtime.controller());
                (
                    Ok(serialize_dispatch_launcher_payload(
                        &self.build_dispatch_launcher_snapshot(),
                    )),
                    true,
                )
            }
            ControlCommand::SelectLauncherHost { host_id } => {
                let Some(launcher) = self.tickets.dispatch_launcher.as_ref() else {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "dispatch launcher is not open".into(),
                        )),
                        false,
                    );
                };
                if launcher.launching {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "dispatch launcher is currently launching".into(),
                        )),
                        false,
                    );
                }
                let Some(host_kind) = self
                    .runtime
                    .controller()
                    .hosts()
                    .iter()
                    .find(|host| host.id == host_id)
                    .map(|host| host.kind.clone())
                else {
                    return (
                        Err(ControlError::Core(CoreError::UnknownHost(host_id))),
                        false,
                    );
                };
                let repo_slug = launcher.ticket.repository.clone();
                let resolved_root = self
                    .tickets
                    .resolve_repo_root_for_host(&repo_slug, Some(&host_kind));
                if let Some(active_launcher) = self.tickets.dispatch_launcher.as_mut() {
                    active_launcher.selected_host_id = host_id;
                    active_launcher.repo_root = resolved_root;
                    active_launcher.error = None;
                    active_launcher.recompute_preview(&self.tickets.config.agents);
                }
                (
                    Ok(serialize_dispatch_launcher_payload(
                        &self.build_dispatch_launcher_snapshot(),
                    )),
                    true,
                )
            }
            ControlCommand::SelectLauncherAgent { agent } => {
                if !is_valid_agent_command(&agent) {
                    return (
                        Err(ControlError::InvalidParams {
                            tool: "select_launcher_agent".into(),
                            message: format!("invalid agent command `{agent}`"),
                        }),
                        false,
                    );
                }
                let Some(launcher) = self.tickets.dispatch_launcher.as_mut() else {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "dispatch launcher is not open".into(),
                        )),
                        false,
                    );
                };
                if launcher.launching {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "dispatch launcher is currently launching".into(),
                        )),
                        false,
                    );
                }
                launcher.selected_agent = agent;
                launcher.error = None;
                launcher.recompute_preview(&self.tickets.config.agents);
                (
                    Ok(serialize_dispatch_launcher_payload(
                        &self.build_dispatch_launcher_snapshot(),
                    )),
                    true,
                )
            }
            ControlCommand::CancelTicketLauncher => {
                let was_open = self.tickets.has_open_dispatch_launcher();
                self.tickets.cancel_dispatch();
                let mut out = BTreeMap::new();
                out.insert("open".into(), JsonValue::Bool(false));
                out.insert("was_open".into(), JsonValue::Bool(was_open));
                (Ok(JsonValue::Object(out)), was_open)
            }
            ControlCommand::CreateSession {
                host_id,
                title,
                working_directory,
                program,
                args,
                agent_profile,
                folder_id,
                activate,
            } => {
                if activate && let Err(err) = self.ensure_window_activatable(cx) {
                    return (Err(err), false);
                }
                if let Some(ref fid) = folder_id
                    && self.runtime.controller().folder(fid).is_none()
                {
                    return (Err(ControlError::Core(CoreError::UnknownFolder(fid.clone()))), false);
                }
                let target_host_id =
                    host_id.unwrap_or_else(|| self.runtime.local_host_id().clone());
                let label_number = self.next_session_label_number;
                let (resolved_program, resolved_args, resolved_cwd, canonical_profile) =
                    if let Some(ref profile_id) = agent_profile {
                        let Some(target_host) = self
                            .runtime
                            .controller()
                            .hosts()
                            .iter()
                            .find(|host| host.id == target_host_id)
                            .cloned()
                        else {
                            return (
                                Err(ControlError::Core(CoreError::UnknownHost(target_host_id))),
                                false,
                            );
                        };
                        let login_shell = LocalPtySessionBackend::default_login_shell();
                        let Some((canonical_id, spawn_cmd)) = resolve_agent_profile_spawn_command(
                            &self.tickets.config.agents,
                            profile_id,
                            self.app_settings.dangerously_skip_permissions,
                            working_directory.clone(),
                            &target_host,
                            &login_shell,
                        ) else {
                            return (
                                Err(ControlError::InvalidParams {
                                    tool: "create_session".into(),
                                    message: format!("unknown agent_profile `{profile_id}`"),
                                }),
                                false,
                            );
                        };
                        let mut final_args = spawn_cmd.args;
                        if !args.is_empty() {
                            final_args.extend(args);
                        }
                        (
                            spawn_cmd.program,
                            final_args,
                            spawn_cmd.working_directory.or(working_directory),
                            Some(canonical_id),
                        )
                    } else {
                        let effective_args = match program.as_deref() {
                            Some(cmd) => {
                                let agents = &self.tickets.config.agents;
                                let args = agents.apply_skip_permissions_flag(
                                    cmd,
                                    args,
                                    self.app_settings.dangerously_skip_permissions,
                                );
                                if &target_host_id == self.runtime.local_host_id() {
                                    let args = apply_local_harness_status_line(
                                        agents,
                                        cmd,
                                        args,
                                        working_directory.as_deref(),
                                    );
                                    apply_local_session_id(agents, cmd, args)
                                } else {
                                    args
                                }
                            }
                            None => args,
                        };
                        (program, effective_args, working_directory, None)
                    };
                let default_label = match canonical_profile.as_deref() {
                    Some(id) => format!("{id} #{label_number}"),
                    None => format!("{target_host_id} #{label_number}"),
                };
                let (session_title, has_explicit_title) = resolve_created_session_title(
                    title.as_deref(),
                    resolved_cwd.as_deref(),
                    default_label,
                );
                match self.runtime.spawn_session(
                    &target_host_id,
                    session_title.clone(),
                    resolved_program,
                    resolved_args,
                    resolved_cwd.clone(),
                ) {
                    Ok(session_id) => {
                        if has_explicit_title
                            && let Err(err) = self.runtime.set_session_user_named(session_id, true)
                        {
                            return (Err(ControlError::Core(err)), true);
                        }
                        if let Some(ref profile_id) = canonical_profile
                            && let Err(err) = self
                                .runtime
                                .set_session_agent_profile(session_id, Some(profile_id.clone()))
                        {
                            return (Err(ControlError::Core(err)), true);
                        }
                        if let Some(ref fid) = folder_id {
                            self.attach_spawned_session_to_folder(session_id, fid);
                        }
                        if &target_host_id != self.runtime.local_host_id() {
                            self.saved_remote_roster_hosts.insert(target_host_id.clone());
                        }
                        if let Some(next_number) = self.next_session_label_number.checked_add(1) {
                            self.next_session_label_number = next_number;
                        }
                        if let Err(err) = self.finish_control_focus_transition(true, activate, cx) {
                            return (Err(err), true);
                        }
                        let mut out = BTreeMap::new();
                        out.insert("session_id".into(), session_id_to_json(session_id));
                        out.insert(
                            "host_id".into(),
                            JsonValue::String(target_host_id.to_string()),
                        );
                        out.insert("title".into(), JsonValue::String(session_title));
                        out.insert(
                            "working_directory".into(),
                            match resolved_cwd {
                                Some(dir) => JsonValue::String(dir),
                                None => JsonValue::Null,
                            },
                        );
                        out.insert(
                            "agent_profile".into(),
                            match canonical_profile {
                                Some(id) => JsonValue::String(id),
                                None => JsonValue::Null,
                            },
                        );
                        out.insert(
                            "folder_id".into(),
                            match folder_id {
                                Some(fid) => JsonValue::String(fid),
                                None => JsonValue::Null,
                            },
                        );
                        out.insert("activated".into(), JsonValue::Bool(activate));
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::RenameSession { session_id, title } => {
                match self.runtime.rename_session(session_id, title.clone()) {
                    Ok(()) => {
                        self.last_error = None;
                        self.mark_pane_snapshot_dirty(TerminalPaneRole::Center, cx);
                        self.persist_sessions_now();
                        self.sync_owod_live_state(self.elapsed_ms());
                        let mut out = BTreeMap::new();
                        out.insert(
                            "session_id".into(),
                            JsonValue::Integer(i64::try_from(session_id.raw()).unwrap_or(i64::MAX)),
                        );
                        out.insert("title".into(), JsonValue::String(title));
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::CloseSession { session_id } => {
                let target_id = match resolve_target_session_id(
                    self.runtime.controller(),
                    session_id,
                    "no active session to close",
                ) {
                    Ok(id) => id,
                    Err(err) => return (Err(err), false),
                };
                match self.close_session_inner(target_id, None, false, cx) {
                    Ok(()) => (
                        Ok(serialize_close_result(self.runtime.controller(), target_id)),
                        true,
                    ),
                    Err(err) => (Err(ControlError::Core(err)), true),
                }
            }
            ControlCommand::SendKeys {
                session_id,
                text,
                keys,
                enter,
                bracketed_paste,
            } => {
                self.runtime.set_timestamp_ms(self.elapsed_ms());
                let target_was_active = session_id.is_none()
                    || self.runtime.controller().active_session_id() == session_id;
                match execute_send_keys(
                    &mut self.runtime,
                    session_id,
                    text,
                    &keys,
                    enter,
                    bracketed_paste,
                ) {
                    Ok(payload) => {
                        self.last_error = None;
                        self.center_terminal_pane.update(cx, |pane, _| {
                            pane.snapshot_dirty = true;
                            if target_was_active {
                                pane.selection.clear();
                            }
                        });
                        (Ok(payload), true)
                    }
                    Err(err) => (Err(err), false),
                }
            }
            ControlCommand::ReadTerminal {
                session_id,
                scrollback_lines,
                offset,
                format,
                copy_to_clipboard,
            } => {
                match execute_read_terminal(
                    &mut self.runtime,
                    session_id,
                    scrollback_lines,
                    offset,
                    format,
                ) {
                    Ok(mut payload) => {
                        if copy_to_clipboard {
                            if let Some(text) = payload
                                .get("text")
                                .and_then(JsonValue::as_str)
                                .map(str::to_string)
                            {
                                self.copy_text_to_clipboard(text, cx);
                            }
                            if let JsonValue::Object(ref mut map) = payload {
                                map.insert("copied".into(), JsonValue::Bool(true));
                            }
                        }
                        (Ok(payload), false)
                    }
                    Err(err) => (Err(err), false),
                }
            }
            ControlCommand::CreateFolder { name, session_id } => {
                if let Some(sid) = session_id
                    && self.runtime.controller().session(sid).is_none()
                {
                    return (Err(ControlError::Core(CoreError::UnknownSession(sid))), false);
                }
                let folder_name = name.as_deref().unwrap_or(DEFAULT_NEW_FOLDER_NAME);
                match self.runtime.create_folder(folder_name) {
                    Ok(folder) => {
                        if let Some(sid) = session_id
                            && let Err(err) = self.runtime.set_session_folder(sid, Some(&folder.id))
                        {
                            return (Err(ControlError::Core(err)), true);
                        }
                        self.last_error = None;
                        self.persist_sessions_now();
                        self.sync_owod_live_state(self.elapsed_ms());
                        let order = self
                            .runtime
                            .controller()
                            .folders()
                            .iter()
                            .position(|f| f.id == folder.id)
                            .unwrap_or(0);
                        let mut out = BTreeMap::new();
                        out.insert("folder".into(), serialize_folder_payload(&folder, order));
                        out.insert(
                            "session_id".into(),
                            session_id.map_or(JsonValue::Null, session_id_to_json),
                        );
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::RenameFolder { folder_id, name } => {
                match self.runtime.rename_folder(&folder_id, name) {
                    Ok(()) => {
                        self.last_error = None;
                        self.persist_sessions_now();
                        self.sync_owod_live_state(self.elapsed_ms());
                        let order = self
                            .runtime
                            .controller()
                            .folders()
                            .iter()
                            .position(|f| f.id == folder_id)
                            .unwrap_or(0);
                        let Some(folder) = self.runtime.controller().folder(&folder_id) else {
                            return (
                                Err(ControlError::Core(CoreError::UnknownFolder(folder_id))),
                                true,
                            );
                        };
                        let mut out = BTreeMap::new();
                        out.insert("folder".into(), serialize_folder_payload(folder, order));
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::SetFolderCollapsed {
                folder_id,
                collapsed,
            } => match self.runtime.set_folder_collapsed(&folder_id, collapsed) {
                Ok(changed) => {
                    self.last_error = None;
                    if changed {
                        self.persist_sessions_now();
                    }
                    let order = self
                        .runtime
                        .controller()
                        .folders()
                        .iter()
                        .position(|f| f.id == folder_id)
                        .unwrap_or(0);
                    let Some(folder) = self.runtime.controller().folder(&folder_id) else {
                        return (
                            Err(ControlError::Core(CoreError::UnknownFolder(folder_id))),
                            changed,
                        );
                    };
                    let mut out = BTreeMap::new();
                    out.insert("folder".into(), serialize_folder_payload(folder, order));
                    out.insert("changed".into(), JsonValue::Bool(changed));
                    (Ok(JsonValue::Object(out)), changed)
                }
                Err(err) => (Err(ControlError::Core(err)), false),
            },
            ControlCommand::MoveSessionToFolder {
                session_id,
                folder_id,
            } => match self
                .runtime
                .set_session_folder(session_id, folder_id.as_deref())
            {
                Ok(changed) => {
                    let expanded = if let Some(ref fid) = folder_id {
                        self.runtime.set_folder_collapsed(fid, false).unwrap_or(false)
                    } else {
                        false
                    };
                    self.last_error = None;
                    if changed || expanded {
                        self.persist_sessions_now();
                        self.sync_owod_live_state(self.elapsed_ms());
                    }
                    let mut out = BTreeMap::new();
                    out.insert("session_id".into(), session_id_to_json(session_id));
                    out.insert(
                        "folder_id".into(),
                        match folder_id {
                            Some(fid) => JsonValue::String(fid),
                            None => JsonValue::Null,
                        },
                    );
                    out.insert("changed".into(), JsonValue::Bool(changed));
                    (Ok(JsonValue::Object(out)), changed || expanded)
                }
                Err(err) => (Err(ControlError::Core(err)), false),
            },
            ControlCommand::UngroupFolder { folder_id } => {
                match self.runtime.delete_folder(&folder_id) {
                    Ok(_) => {
                        self.last_error = None;
                        self.persist_sessions_now();
                        self.sync_owod_live_state(self.elapsed_ms());
                        let mut out = BTreeMap::new();
                        out.insert("folder_id".into(), JsonValue::String(folder_id));
                        out.insert("ungrouped".into(), JsonValue::Bool(true));
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::CloseFolder { folder_id } => {
                if self.runtime.controller().folder(&folder_id).is_none() {
                    return (
                        Err(ControlError::Core(CoreError::UnknownFolder(folder_id))),
                        false,
                    );
                }
                let member_ids: Vec<SessionId> = self
                    .runtime
                    .controller()
                    .sessions()
                    .iter()
                    .filter(|session| session.folder_id.as_deref() == Some(folder_id.as_str()))
                    .map(|session| session.id)
                    .collect();
                for sid in &member_ids {
                    if let Err(err) = self.close_session_inner(*sid, None, false, cx) {
                        return (Err(ControlError::Core(err)), true);
                    }
                }
                if self.runtime.controller().folder(&folder_id).is_some()
                    && let Err(err) = self.runtime.delete_folder(&folder_id)
                {
                    return (Err(ControlError::Core(err)), true);
                }
                self.persist_sessions_now();
                self.sync_owod_live_state(self.elapsed_ms());
                let mut out = BTreeMap::new();
                out.insert("folder_id".into(), JsonValue::String(folder_id));
                out.insert(
                    "closed_session_ids".into(),
                    JsonValue::Array(member_ids.into_iter().map(session_id_to_json).collect()),
                );
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::ReorderSidebarItems {
                session_ids,
                folder_ids,
            } => match execute_reorder_sidebar_items(
                &mut self.runtime,
                session_ids.as_deref(),
                folder_ids.as_deref(),
            ) {
                Ok(payload) => {
                    self.last_error = None;
                    self.persist_sessions_now();
                    self.sync_owod_live_state(self.elapsed_ms());
                    (Ok(payload), true)
                }
                Err(err) => (Err(err), false),
            },
            ControlCommand::ListAgentProfiles => (
                Ok(serialize_agent_profiles_payload(
                    &self.tickets.config.agents,
                    self.tickets.config.default_agent.as_str(),
                )),
                false,
            ),
            ControlCommand::ListUnattachedTmuxPanes => {
                let live_sessions = self.live_sessions_by_tmux_pane();
                let panes = self.unattached_live_panes_excluding(&live_sessions);
                let items: Vec<JsonValue> = panes
                    .into_iter()
                    .map(|pane| {
                        let mut obj = BTreeMap::new();
                        obj.insert("host_id".into(), JsonValue::String(pane.host_id.to_string()));
                        obj.insert("tmux_pane_id".into(), JsonValue::String(pane.tmux_pane_id));
                        obj.insert(
                            "tmux_window_id".into(),
                            JsonValue::String(pane.tmux_window_id),
                        );
                        obj.insert("title".into(), JsonValue::String(pane.title));
                        obj.insert(
                            "working_directory".into(),
                            pane.working_directory
                                .map_or(JsonValue::Null, JsonValue::String),
                        );
                        obj.insert(
                            "current_command".into(),
                            pane.current_command
                                .map_or(JsonValue::Null, JsonValue::String),
                        );
                        JsonValue::Object(obj)
                    })
                    .collect();
                let mut out = BTreeMap::new();
                out.insert("panes".into(), JsonValue::Array(items));
                (Ok(JsonValue::Object(out)), false)
            }
            ControlCommand::AttachTmuxPane {
                host_id,
                tmux_pane_id,
            } => {
                let live_sessions = self.live_sessions_by_tmux_pane();
                let unattached = self.unattached_live_panes_excluding(&live_sessions);
                let Some(pane) = unattached
                    .into_iter()
                    .find(|p| p.host_id == host_id && p.tmux_pane_id == tmux_pane_id)
                else {
                    return (
                        Err(ControlError::ExecutionFailed(format!(
                            "no unattached tmux pane `{tmux_pane_id}` on host `{host_id}`"
                        ))),
                        false,
                    );
                };
                self.last_error = None;
                self.attach_unattached_pane(pane, None, None, cx);
                if let Some(err) = self.last_error.clone() {
                    return (Err(ControlError::ExecutionFailed(err)), true);
                }
                let Some(attached_id) =
                    self.find_live_session_for_tmux_pane(&host_id, &tmux_pane_id)
                else {
                    return (
                        Err(ControlError::ExecutionFailed(format!(
                            "failed to attach tmux pane `{tmux_pane_id}` on host `{host_id}`"
                        ))),
                        true,
                    );
                };
                let mut out = BTreeMap::new();
                out.insert("host_id".into(), JsonValue::String(host_id.to_string()));
                out.insert("tmux_pane_id".into(), JsonValue::String(tmux_pane_id));
                out.insert("session_id".into(), session_id_to_json(attached_id));
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::ListSessionHistory => {
                let items: Vec<JsonValue> = self
                    .session_history
                    .entries()
                    .iter()
                    .enumerate()
                    .map(|(index, entry)| {
                        let mut obj = BTreeMap::new();
                        obj.insert(
                            "index".into(),
                            JsonValue::Integer(i64::try_from(index).unwrap_or(i64::MAX)),
                        );
                        obj.insert("title".into(), JsonValue::String(entry.title.clone()));
                        obj.insert(
                            "host_id".into(),
                            JsonValue::String(entry.host_id.to_string()),
                        );
                        obj.insert(
                            "working_directory".into(),
                            entry
                                .working_directory
                                .clone()
                                .map_or(JsonValue::Null, JsonValue::String),
                        );
                        obj.insert(
                            "closed_at_ms".into(),
                            JsonValue::Integer(
                                i64::try_from(entry.closed_at_ms).unwrap_or(i64::MAX),
                            ),
                        );
                        obj.insert(
                            "tmux_pane_id".into(),
                            entry
                                .tmux_pane_id
                                .clone()
                                .map_or(JsonValue::Null, JsonValue::String),
                        );
                        obj.insert(
                            "linked_ticket_id".into(),
                            entry
                                .linked_ticket_id
                                .as_ref()
                                .map_or(JsonValue::Null, |t| {
                                    JsonValue::String(t.as_str().to_string())
                                }),
                        );
                        JsonValue::Object(obj)
                    })
                    .collect();
                let mut out = BTreeMap::new();
                out.insert("entries".into(), JsonValue::Array(items));
                (Ok(JsonValue::Object(out)), false)
            }
            ControlCommand::ReopenClosedSession {
                index,
                tmux_pane_id,
                title,
            } => {
                let matched = self.find_session_history_entry(
                    index,
                    tmux_pane_id.as_deref(),
                    title.as_deref(),
                );
                let Some(entry) = matched else {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "no matching closed session history entry found".into(),
                        )),
                        false,
                    );
                };
                let entry_title = entry.title.clone();
                self.last_error = None;
                self.reopen_session_from_history(entry, None, cx);
                if let Some(err) = self.last_error.clone() {
                    return (Err(ControlError::ExecutionFailed(err)), true);
                }
                let mut out = BTreeMap::new();
                out.insert("reopened".into(), JsonValue::Bool(true));
                out.insert("title".into(), JsonValue::String(entry_title));
                out.insert(
                    "session_id".into(),
                    self.runtime
                        .controller()
                        .active_session_id()
                        .map_or(JsonValue::Null, session_id_to_json),
                );
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::DeleteSessionHistoryEntry {
                index,
                tmux_pane_id,
                title,
            } => {
                let matched = self.find_session_history_entry(
                    index,
                    tmux_pane_id.as_deref(),
                    title.as_deref(),
                );
                let Some(entry) = matched else {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "no matching closed session history entry found".into(),
                        )),
                        false,
                    );
                };
                let entry_title = entry.title.clone();
                self.delete_session_history_entry(entry, cx);
                let mut out = BTreeMap::new();
                out.insert("removed".into(), JsonValue::Bool(true));
                out.insert("title".into(), JsonValue::String(entry_title));
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::ClearSessionHistory => {
                self.clear_session_history(cx);
                let mut out = BTreeMap::new();
                out.insert("cleared".into(), JsonValue::Bool(true));
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::ClearAllSessions => {
                let before = clearable_user_session_ids(self.runtime.controller()).len();
                self.mark_clearable_sessions_force_kill_tmux();
                self.clear_all_sessions(cx);
                let mut out = BTreeMap::new();
                out.insert(
                    "closed_count".into(),
                    JsonValue::Integer(i64::try_from(before).unwrap_or(i64::MAX)),
                );
                out.insert(
                    "remaining_sessions".into(),
                    JsonValue::Integer(
                        i64::try_from(self.runtime.controller().sessions().len())
                            .unwrap_or(i64::MAX),
                    ),
                );
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::DeletePreset { slug } => {
                let Some(dir) = default_workspace_presets_dir() else {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "workspace presets directory is unavailable".into(),
                        )),
                        false,
                    );
                };
                match delete_workspace_preset(&dir, &slug) {
                    Ok(removed) => {
                        self.refresh_open_session_tracker();
                        let mut out = BTreeMap::new();
                        out.insert("deleted".into(), JsonValue::Bool(true));
                        out.insert("slug".into(), JsonValue::String(slug));
                        out.insert(
                            "path".into(),
                            JsonValue::String(removed.display().to_string()),
                        );
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::ExecutionFailed(err.to_string())), false),
                }
            }
            ControlCommand::RefreshAll => {
                self.refresh_all_and_redraw_terminal(cx);
                (Ok(control_ok_payload("refreshed", "all")), true)
            }
            ControlCommand::RefreshTickets => {
                self.refresh_tickets(cx);
                (Ok(control_ok_payload("refreshed", "tickets")), true)
            }
            ControlCommand::RefreshArtifacts => {
                self.refresh_discovered_artifacts(cx);
                (Ok(control_ok_payload("refreshed", "artifacts")), true)
            }
            ControlCommand::RefreshSystemMonitor => {
                self.handle_system_monitor_webview_action(SystemMonitorWebViewAction::Refresh, cx);
                (Ok(control_ok_payload("refreshed", "system_monitor")), true)
            }
            ControlCommand::ClearScrollback { role } => {
                let pane_role = match role {
                    TerminalRoleTarget::Center => TerminalPaneRole::Center,
                    TerminalRoleTarget::Helper => TerminalPaneRole::Helper,
                };
                self.clear_pane_scrollback(pane_role, cx);
                (Ok(control_ok_payload("role", role.as_str())), true)
            }
            ControlCommand::CopyTerminalScreen {
                session_id,
                role,
                format,
            } => {
                let target_id = if let Some(sid) = session_id {
                    Some(sid)
                } else if role == TerminalRoleTarget::Helper {
                    let Some(helper_id) = self.runtime.controller().helper_session_id() else {
                        return (
                            Err(ControlError::ExecutionFailed(
                                "no active helper session to copy".into(),
                            )),
                            false,
                        );
                    };
                    Some(helper_id)
                } else {
                    self.runtime.controller().active_session_id()
                };
                match execute_read_terminal(&mut self.runtime, target_id, None, None, format) {
                    Ok(mut payload) => {
                        if let Some(text) = payload
                            .get("text")
                            .and_then(JsonValue::as_str)
                            .map(str::to_string)
                        {
                            self.copy_text_to_clipboard(text, cx);
                        }
                        if let JsonValue::Object(ref mut map) = payload {
                            map.insert("role".into(), JsonValue::String(role.as_str().into()));
                            map.insert("copied".into(), JsonValue::Bool(true));
                        }
                        (Ok(payload), false)
                    }
                    Err(err) => (Err(err), false),
                }
            }
            ControlCommand::ShareArtifactGist { path, title } => {
                let resolved_path = path
                    .map(PathBuf::from)
                    .or_else(|| self.center_webview.active_view().artifact_path().map(Path::to_path_buf));
                let Some(target_path) = resolved_path else {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "no active artifact to share; pass `path` explicitly".into(),
                        )),
                        false,
                    );
                };
                let share_title = title.unwrap_or_else(|| {
                    target_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("Artifact")
                        .to_string()
                });
                self.share_center_stage_artifact(target_path.clone(), share_title.clone(), cx);
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert(
                    "path".into(),
                    JsonValue::String(target_path.display().to_string()),
                );
                out.insert("title".into(), JsonValue::String(share_title));
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::OpenArtifactInBrowser { path } => {
                let resolved_path = path
                    .map(PathBuf::from)
                    .or_else(|| self.center_webview.active_view().artifact_path().map(Path::to_path_buf));
                let Some(target_path) = resolved_path else {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "no active artifact to open in browser; pass `path` explicitly".into(),
                        )),
                        false,
                    );
                };
                self.open_center_artifact_in_external_browser(&target_path, cx);
                (
                    Ok(control_ok_payload(
                        "path",
                        &target_path.display().to_string(),
                    )),
                    true,
                )
            }
            ControlCommand::ShowTerminalKeepTabs => {
                self.show_terminal_keep_center_tabs_inner(None, cx);
                (Ok(control_ok_payload("center_view", "terminal")), true)
            }
            ControlCommand::OpenSampleArtifact { kind } => {
                let sample_dir = std::env::temp_dir().join("owo-mux-sample-artifacts");
                let resolved = match kind {
                    SampleArtifactKind::Wasm => {
                        crate::artifact_server::materialize_sample_wasm_artifact(&sample_dir)
                    }
                    SampleArtifactKind::Html => {
                        crate::artifact_server::materialize_sample_html_artifact(&sample_dir)
                    }
                };
                match resolved {
                    Ok(artifact) => {
                        let path_str = match (artifact.root_dir(), artifact.entry_relative_path()) {
                            (Some(root), Some(entry)) => root.join(entry).display().to_string(),
                            (Some(root), None) => root.display().to_string(),
                            (None, Some(entry)) => entry.to_string(),
                            (None, None) => artifact.display_label(),
                        };
                        if let Err(err) = self.artifact_panel.open_artifact(artifact) {
                            return (Err(ControlError::Core(err)), false);
                        }
                        self.notify_panels(
                            PanelDirtyMask::RIGHT_DRAWER.union(PanelDirtyMask::SHELL_CHROME),
                            cx,
                        );
                        let mut out = BTreeMap::new();
                        out.insert("ok".into(), JsonValue::Bool(true));
                        out.insert("kind".into(), JsonValue::String(kind.as_str().into()));
                        out.insert("path".into(), JsonValue::String(path_str));
                        (Ok(JsonValue::Object(out)), true)
                    }
                    Err(err) => (Err(ControlError::Core(err)), false),
                }
            }
            ControlCommand::EnsureHelperSession => {
                let helper_id = self.ensure_docked_helper_session_inner(None, cx);
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(helper_id.is_some()));
                out.insert(
                    "session_id".into(),
                    helper_id.map_or(JsonValue::Null, session_id_to_json),
                );
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::RestartHelperSession => {
                let helper_id = self.restart_helper_session_inner(None, cx);
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(helper_id.is_some()));
                out.insert(
                    "session_id".into(),
                    helper_id.map_or(JsonValue::Null, session_id_to_json),
                );
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::LaunchSpeak => {
                let launched = self.launch_owo_speak_and_repoll(cx);
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("launched".into(), JsonValue::Bool(launched));
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::RefreshSpeakTranscripts => {
                self.refresh_speak_transcripts(cx);
                (Ok(control_ok_payload("refreshed", "speak")), true)
            }
            ControlCommand::SelectSpeakTab { tab } => {
                let panel_tab = match tab {
                    SpeakTabTarget::All | SpeakTabTarget::Dictations => {
                        crate::panels::SpeakFilterTab::Dictation
                    }
                    SpeakTabTarget::Meetings => crate::panels::SpeakFilterTab::Meetings,
                    SpeakTabTarget::Snippets => crate::panels::SpeakFilterTab::Snippets,
                };
                self.select_speak_filter_tab(panel_tab, cx);
                (Ok(control_ok_payload("tab", tab.as_str())), true)
            }
            ControlCommand::OpenSpeakTranscript { id } => {
                self.open_speak_transcript(id.clone(), cx);
                (Ok(control_ok_payload("id", &id)), true)
            }
            ControlCommand::CloseSpeakTranscript => {
                self.close_speak_transcript_detail(cx);
                (Ok(control_ok_payload("closed", "transcript")), true)
            }
            ControlCommand::InsertSpeakTranscript { text, id } => {
                let resolved_text = text.or_else(|| {
                    let detail = self.transcripts_panel.selected_detail.as_ref()?;
                    if id.as_deref().is_some_and(|want| detail.id != want) {
                        return None;
                    }
                    Some(detail.clean_text.clone())
                });
                let Some(content) = resolved_text else {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "no transcript text available to insert; pass `text` or open a transcript first".into(),
                        )),
                        false,
                    );
                };
                let byte_len = content.len();
                self.insert_speak_text_into_active_terminal(
                    content,
                    "Inserted transcript into terminal",
                    cx,
                );
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert(
                    "bytes".into(),
                    JsonValue::Integer(i64::try_from(byte_len).unwrap_or(i64::MAX)),
                );
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::SelectSystemMonitorHost { host_id } => {
                if !self
                    .runtime
                    .controller()
                    .hosts()
                    .iter()
                    .any(|host| host.id == host_id)
                {
                    return (Err(ControlError::Core(CoreError::UnknownHost(host_id))), false);
                }
                self.select_system_monitor_host(host_id.clone(), cx);
                (Ok(control_ok_payload("host_id", host_id.as_str())), true)
            }
            ControlCommand::NudgeDailyAudit => {
                let nudged = self.nudge_active_session_daily_audit_inner(None, cx);
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("nudged".into(), JsonValue::Bool(nudged));
                (Ok(JsonValue::Object(out)), nudged)
            }
            ControlCommand::ListLocalBuddyPacks => {
                let active_id = self.buddies.controller.active_local_pack_id();
                let packs: Vec<JsonValue> = self
                    .local_buddy_packs
                    .iter()
                    .map(|pack| {
                        let characters: Vec<JsonValue> = pack
                            .characters()
                            .iter()
                            .map(|ch| {
                                let mut ch_obj = BTreeMap::new();
                                ch_obj.insert("id".into(), JsonValue::String(ch.id().to_string()));
                                ch_obj.insert(
                                    "label".into(),
                                    JsonValue::String(ch.label().to_string()),
                                );
                                JsonValue::Object(ch_obj)
                            })
                            .collect();
                        let mut obj = BTreeMap::new();
                        obj.insert("id".into(), JsonValue::String(pack.id().to_string()));
                        obj.insert("label".into(), JsonValue::String(pack.label().to_string()));
                        obj.insert(
                            "active".into(),
                            JsonValue::Bool(active_id == Some(pack.id())),
                        );
                        obj.insert("characters".into(), JsonValue::Array(characters));
                        JsonValue::Object(obj)
                    })
                    .collect();
                let mut out = BTreeMap::new();
                out.insert("packs".into(), JsonValue::Array(packs));
                out.insert(
                    "active_pack_id".into(),
                    active_id.map_or(JsonValue::Null, |id| JsonValue::String(id.to_string())),
                );
                (Ok(JsonValue::Object(out)), false)
            }
            ControlCommand::PreviewAmbient {
                preset,
                custom_ambient_id,
            } => {
                if let Some(ref id) = custom_ambient_id
                    && self.assets.ambient(id).is_none()
                {
                    return (
                        Err(ControlError::ExecutionFailed(format!(
                            "unknown custom ambient `{id}`"
                        ))),
                        false,
                    );
                }
                if let Some(p) = preset {
                    self.preview_ambient_preset(p, cx);
                } else if let Some(ref id) = custom_ambient_id {
                    self.preview_custom_ambient(id, cx);
                }
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert(
                    "preset".into(),
                    preset.map_or(JsonValue::Null, |p| JsonValue::String(p.slug().into())),
                );
                out.insert(
                    "custom_ambient_id".into(),
                    custom_ambient_id.map_or(JsonValue::Null, JsonValue::String),
                );
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::ClearAmbientPreview => {
                let cleared = self
                    .handle_ambient_webview_action(AmbientWebViewAction::ClearPreview, cx);
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("cleared".into(), JsonValue::Bool(cleared));
                (Ok(JsonValue::Object(out)), cleared)
            }
            ControlCommand::NextAmbientPreset => {
                let next = self.next_ambient_preset_inner(None, cx);
                (Ok(control_ok_payload("preset", next.slug())), true)
            }
            ControlCommand::CyclePanelLayout => {
                self.cycle_panel_layout_panels_inner(None, cx);
                (
                    Ok(serialize_layout_payload(self.runtime.controller())),
                    true,
                )
            }
            ControlCommand::ToggleDrawerSection { drawer, session_id } => {
                if self.runtime.controller().session(session_id).is_none() {
                    return (
                        Err(ControlError::Core(CoreError::UnknownSession(session_id))),
                        false,
                    );
                }
                match drawer {
                    DrawerSectionTarget::Tickets => {
                        self.toggle_ticket_session_section(session_id, cx);
                    }
                    DrawerSectionTarget::Artifacts => {
                        self.toggle_artifact_session_section(session_id, cx);
                    }
                }
                let mut out = BTreeMap::new();
                out.insert("ok".into(), JsonValue::Bool(true));
                out.insert("drawer".into(), JsonValue::String(drawer.as_str().into()));
                out.insert("session_id".into(), session_id_to_json(session_id));
                (Ok(JsonValue::Object(out)), true)
            }
            ControlCommand::DismissTicketDispatchNotice => {
                self.dismiss_ticket_dispatch_notice(cx);
                (
                    Ok(control_ok_payload("dismissed", "ticket_dispatch_notice")),
                    true,
                )
            }
            ControlCommand::RequestOrchestrate { .. } => (
                Err(ControlError::CapabilityDenied {
                    tool: owo_mux_core::canonical_mcp_tool_name("request_orchestrate"),
                    tier: owo_mux_core::CapabilityTier::Orchestrate,
                    reason: "request_orchestrate must be staged via a Micro-Approval Card".into(),
                }),
                false,
            ),
            ControlCommand::GetApproval { approval_id } => (
                Err(ControlError::ExecutionFailed(format!(
                    "approval card `{approval_id}` is managed by control_socket"
                ))),
                false,
            ),
            ControlCommand::DispatchTicket { .. }
            | ControlCommand::ConfirmTicketLauncher
            | ControlCommand::Quit => (
                Err(ControlError::ExecutionFailed(
                    "async control command must run on the async dispatcher".into(),
                )),
                false,
            ),
        }
    }

    /// Resolves a closed Session history entry by 0-based index, `tmux_pane_id`, or `title`.
    fn find_session_history_entry(
        &self,
        index: Option<usize>,
        tmux_pane_id: Option<&str>,
        title: Option<&str>,
    ) -> Option<SessionHistoryEntry> {
        let entries = self.session_history.entries();
        if let Some(idx) = index {
            return entries.get(idx).cloned();
        }
        if let Some(pane_id) = tmux_pane_id {
            return entries
                .iter()
                .find(|entry| entry.tmux_pane_id.as_deref() == Some(pane_id))
                .cloned();
        }
        if let Some(want_title) = title {
            return entries
                .iter()
                .find(|entry| entry.title == want_title)
                .cloned();
        }
        None
    }

    /// Collects per-Host live connection statuses from `MultiHostSessionBackend` for `get_state`.
    pub(super) fn build_host_connection_statuses(&self) -> BTreeMap<HostId, HostConnectionStatus> {
        let backend = self.runtime.session_backend();
        self.runtime
            .controller()
            .hosts()
            .iter()
            .map(|host| {
                let status = match host.kind {
                    HostKind::Local => HostConnectionStatus::Local,
                    HostKind::RemoteSsh { .. } => {
                        match backend.remote_connection_status(&host.id) {
                            Some(RemoteConnectionStatus::Connecting) => {
                                HostConnectionStatus::Connecting
                            }
                            Some(RemoteConnectionStatus::Connected) => {
                                HostConnectionStatus::Connected
                            }
                            Some(RemoteConnectionStatus::Reconnecting {
                                attempt,
                                last_error,
                            }) => HostConnectionStatus::Reconnecting {
                                attempt,
                                last_error,
                            },
                            Some(RemoteConnectionStatus::Disconnected) | None => {
                                HostConnectionStatus::Disconnected
                            }
                        }
                    }
                };
                (host.id.clone(), status)
            })
            .collect()
    }

    /// Projects the live `ArtifactPanelHost` metadata into a pure-Rust `ArtifactStateSnapshot`.
    pub(super) fn build_artifact_state_snapshot(&self) -> ArtifactStateSnapshot {
        let active = self.artifact_panel.active_artifact();
        let title = active.map(|artifact| {
            self.artifact_panel
                .custom_title()
                .map_or_else(|| artifact.display_label(), ToOwned::to_owned)
        });
        let mut discovered = self.runtime.all_discovered_artifacts();
        discovered.truncate(MAX_CONTROL_STATE_DISCOVERED_ARTIFACTS);
        ArtifactStateSnapshot {
            open: active.is_some(),
            panel_visible: self
                .runtime
                .controller()
                .is_panel_visible(PanelSlot::Artifact),
            kind: active.map(owo_mux_core::ResolvedArtifact::kind),
            title,
            url: self.artifact_panel.active_url().map(ToOwned::to_owned),
            root_dir: active
                .and_then(|artifact| artifact.root_dir())
                .map(|path| path.to_string_lossy().into_owned()),
            entry_relative_path: active
                .and_then(|artifact| artifact.entry_relative_path())
                .map(ToOwned::to_owned),
            revision: self.artifact_panel.revision(),
            active_wasm_panel_id: self.active_wasm_panel_id.clone(),
            error: self.artifact_panel.error_message().map(ToOwned::to_owned),
            active_session_discovered_count: self.runtime.active_session_artifact_count(),
            total_discovered_count: self.runtime.total_discovered_artifact_count(),
            discovered,
        }
    }

    /// Projects the live Tickets Dispatch launcher state into a pure-Rust `DispatchLauncherSnapshot`.
    pub(super) fn build_dispatch_launcher_snapshot(&self) -> DispatchLauncherSnapshot {
        let Some(launcher) = self.tickets.dispatch_launcher.as_ref() else {
            return DispatchLauncherSnapshot::default();
        };
        let (branch, worktree_path, preview_error) = match &launcher.cached_preview {
            Ok(plan) => (
                Some(plan.branch_name.clone()),
                Some(plan.worktree_path.clone()),
                None,
            ),
            Err(err) => (None, None, Some(err.clone())),
        };
        DispatchLauncherSnapshot {
            open: true,
            ticket_id: Some(launcher.ticket.id.clone()),
            ticket_title: Some(launcher.ticket.title.clone()),
            host_id: Some(launcher.selected_host_id.clone()),
            agent: Some(launcher.selected_agent.clone()),
            repo_root: launcher.repo_root.clone(),
            branch,
            worktree_path,
            preview_error,
            launching: launcher.launching,
            error: launcher.error.clone(),
        }
    }

    /// Projects the live `TicketsPanelState` into a pure-Rust `TicketsStateSnapshot`.
    pub(super) fn build_tickets_state_snapshot(&self) -> TicketsStateSnapshot {
        let grouped = &self.tickets.cached_grouped;
        let visible_tickets = grouped
            .frontier
            .iter()
            .chain(grouped.active.iter())
            .chain(grouped.blocked.iter())
            .map(|ticket| {
                ticket
                    .record
                    .to_domain_ticket(ticket.state, ticket.linked_session_id)
            })
            .collect();
        let (sync_completed, sync_total, syncing_repo) = self.tickets.sync_phase.progress();
        TicketsStateSnapshot {
            filter: self.tickets.filter,
            current_repo: self.tickets.current_repo.clone(),
            watched_repos: self.tickets.watched_repos(),
            loading: self.tickets.loading,
            refresh_in_flight: self.tickets.refresh_in_flight,
            sync_phase: self.tickets.sync_phase.clone(),
            sync_completed,
            sync_total,
            syncing_repo: syncing_repo.cloned(),
            last_synced_at_ms: self.tickets.effective_last_synced_at_ms(),
            config_error: self.tickets.config_error.clone(),
            status_error: self.tickets.status_error.clone(),
            visible_tickets,
            frontier_count: grouped.frontier.len(),
            active_count: grouped.active.len(),
            blocked_count: grouped.blocked.len(),
            dispatch_launcher: self.build_dispatch_launcher_snapshot(),
        }
    }

    /// Validates and confirms the currently open Dispatch launcher asynchronously, replying over `reply`.
    pub(super) fn execute_control_confirm_launcher(
        &mut self,
        reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
        timed_out: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(launcher) = self.tickets.dispatch_launcher.as_ref() else {
            let _ = reply.send(Err(ControlError::ExecutionFailed(
                "dispatch launcher is not open".into(),
            )));
            return false;
        };
        if launcher.launching {
            let _ = reply.send(Err(ControlError::ExecutionFailed(
                "dispatch launcher is already launching".into(),
            )));
            return false;
        }
        let plan = match &launcher.cached_preview {
            Ok(plan) => plan.clone(),
            Err(err) => {
                let _ = reply.send(Err(ControlError::ExecutionFailed(err.clone())));
                return false;
            }
        };
        if let Some(&existing_session) = self
            .runtime
            .controller()
            .linked_sessions_by_ticket()
            .get(&plan.ticket_id)
        {
            let _ = reply.send(Err(ControlError::ExecutionFailed(format!(
                "ticket {} is already linked to active {existing_session}",
                plan.ticket_id
            ))));
            return false;
        }
        if self.in_flight_dispatches.contains(&plan.ticket_id) {
            let _ = reply.send(Err(ControlError::ExecutionFailed(format!(
                "ticket {} already has a dispatch in progress",
                plan.ticket_id
            ))));
            return false;
        }
        let Some(host) = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .find(|candidate| candidate.id == plan.host_id)
            .cloned()
        else {
            let _ = reply.send(Err(ControlError::Core(CoreError::UnknownHost(
                plan.host_id,
            ))));
            return false;
        };

        if let Some(active_launcher) = self.tickets.dispatch_launcher.as_mut() {
            active_launcher.launching = true;
            active_launcher.error = None;
        }
        self.in_flight_dispatches.insert(plan.ticket_id.clone());
        let tracked_ticket_id = plan.ticket_id.clone();
        self.tickets.dispatch_generation = self.tickets.dispatch_generation.wrapping_add(1);
        let dispatch_generation = self.tickets.dispatch_generation;
        self.tickets.dispatch_task = None;

        cx.spawn(async move |this, cx| {
            let background_plan = plan.clone();
            let background_host = host.clone();
            let worktree_result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                prepare_worktree_for_host(&background_plan, &background_host)
            })
            .await;

            let update_outcome = this.update(cx, |shell, cx| {
                shell.in_flight_dispatches.remove(&tracked_ticket_id);
                if shell.tickets.dispatch_generation != dispatch_generation {
                    let _ = reply.send(Err(ControlError::ExecutionFailed(
                        "dispatch launcher was canceled while launching".into(),
                    )));
                    return;
                }
                if timed_out.load(Ordering::SeqCst) {
                    if let Some(active_launcher) = shell.tickets.dispatch_launcher.as_mut()
                        && active_launcher.ticket.id == plan.ticket_id
                    {
                        active_launcher.launching = false;
                    }
                    cx.notify();
                    return;
                }
                match worktree_result {
                    Ok(_) => match shell.finish_dispatched_session(&plan, &host, cx) {
                        Ok(session_id) => {
                            cx.notify();
                            let _ = reply.send(Ok(serialize_dispatch_result(session_id, &plan)));
                        }
                        Err(err) => {
                            if let Some(active_launcher) = shell.tickets.dispatch_launcher.as_mut()
                                && active_launcher.ticket.id == plan.ticket_id
                            {
                                active_launcher.launching = false;
                                active_launcher.error = Some(err.to_string());
                            }
                            cx.notify();
                            let _ = reply.send(Err(ControlError::Core(err)));
                        }
                    },
                    Err(err) => {
                        if let Some(active_launcher) = shell.tickets.dispatch_launcher.as_mut()
                            && active_launcher.ticket.id == plan.ticket_id
                        {
                            active_launcher.launching = false;
                            active_launcher.error = Some(err.to_string());
                        }
                        cx.notify();
                        let _ = reply.send(Err(ControlError::Core(err)));
                    }
                }
            });
            if update_outcome.is_err() {
                let _ = reply.send(Err(ControlError::ExecutionFailed(
                    "OwO Mux window closed during confirm_ticket_launcher".into(),
                )));
            }
        })
        .detach();
        true
    }

    /// Spawns and links a Session for a prepared worktree `DispatchPlan`, rolling back on link failure and claiming the issue asynchronously.
    pub(super) fn finish_dispatched_session(
        &mut self,
        plan: &DispatchPlan,
        host: &Host,
        cx: &mut Context<Self>,
    ) -> Result<SessionId, CoreError> {
        if let Some(&existing) = self
            .runtime
            .controller()
            .linked_sessions_by_ticket()
            .get(&plan.ticket_id)
        {
            return Err(CoreError::backend(
                "dispatch ticket",
                format!(
                    "ticket {} is already linked to active {existing}",
                    plan.ticket_id
                ),
            ));
        }
        let login_shell = LocalPtySessionBackend::default_login_shell();
        let mut effective_plan = plan.clone();
        effective_plan.agent_args = self.tickets.config.agents.apply_skip_permissions_flag(
            &effective_plan.agent_profile,
            effective_plan.agent_args,
            self.app_settings.dangerously_skip_permissions,
        );
        if matches!(host.kind, HostKind::Local) {
            effective_plan.agent_args = apply_local_session_id(
                &self.tickets.config.agents,
                &effective_plan.agent_profile,
                apply_local_harness_status_line(
                    &self.tickets.config.agents,
                    &effective_plan.agent_profile,
                    effective_plan.agent_args,
                    Some(&effective_plan.worktree_path),
                ),
            );
        }
        let spawn_command = build_dispatch_spawn_command(&effective_plan, host, &login_shell);
        let session_id = self.runtime.spawn_session(
            &plan.host_id,
            plan.session_title.clone(),
            spawn_command.program,
            spawn_command.args,
            spawn_command.working_directory,
        )?;
        if !plan.session_title.trim().is_empty() {
            self.runtime.set_session_user_named(session_id, true)?;
        }
        if let Some(canonical_profile_id) = self
            .tickets
            .config
            .agents
            .resolve_profile(&effective_plan.agent_profile)
            .map(|profile| profile.id.clone())
            && let Err(err) = self
                .runtime
                .set_session_agent_profile(session_id, Some(canonical_profile_id))
        {
            eprintln!("owo-mux failed to record agent profile for dispatched session: {err}");
        }
        if let Err(err) = self.runtime.link_session_to_ticket(
            session_id,
            plan.ticket_id.clone(),
            Some(plan.buddy_note.clone()),
        ) {
            // Roll back orphan session on link failure instead of leaving unlinked state (`RULE-025`).
            if let Err(close_err) = self.runtime.close_session(session_id) {
                eprintln!("owo-mux failed to roll back unlinked session {session_id}: {close_err}");
            }
            return Err(err);
        }

        if self
            .tickets
            .dispatch_launcher
            .as_ref()
            .is_some_and(|launcher| launcher.ticket.id == plan.ticket_id)
        {
            self.tickets.dispatch_launcher = None;
            self.tickets.dispatch_task = None;
        }
        self.selected_kanban_ticket_id = None;
        self.sync_active_session_repo(cx);
        self.sync_tickets_to_controller();
        self.last_error = None;
        self.center_terminal_pane.update(cx, |pane, _| {
            pane.snapshot_dirty = true;
            pane.scroll.reset();
        });
        self.pending_terminal_focus = true;
        self.user_switched_session = true;
        self.persist_sessions_now();
        self.reschedule_deadline_timer_if_sooner(cx);

        // Claim the GitHub Issue asynchronously in a detached task so parallel dispatches never cancel each other.
        let source = self.tickets.source.clone();
        let claim_repo = plan.repository.clone();
        let claim_number = plan.issue_number;
        cx.spawn(async move |this, cx| {
            let claim_result = spawn_future_on_qos_queue(ThreadQosClass::Utility, async move {
                source.claim(&claim_repo, claim_number).await
            })
            .await;
            if let Err(err) = claim_result {
                let _ = this.update(cx, |shell, cx| {
                    shell.tickets.status_error = Some(format!("Claim failed: {err}"));
                    shell.reschedule_deadline_timer(cx);
                    cx.notify();
                });
            }
        })
        .detach();

        Ok(session_id)
    }

    /// Validates and executes an async MCP `dispatch_ticket` request on a `QOS_CLASS_UTILITY` libdispatch queue, replying over `reply`.
    pub(super) fn execute_control_dispatch_ticket(
        &mut self,
        ticket_id: TicketId,
        host_id: Option<HostId>,
        agent: Option<String>,
        reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
        timed_out: Arc<AtomicBool>,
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
        if self.in_flight_dispatches.contains(&ticket_id) {
            let _ = reply.send(Err(ControlError::ExecutionFailed(format!(
                "ticket {ticket_id} already has a dispatch in progress"
            ))));
            return;
        }
        let Some(record) = self
            .tickets
            .records
            .iter()
            .find(|candidate| candidate.id == ticket_id && candidate.is_open)
            .cloned()
        else {
            let _ = reply.send(Err(ControlError::Core(CoreError::UnknownTicket(ticket_id))));
            return;
        };
        let host = match host_id {
            Some(explicit_id) => {
                let Some(found) = self
                    .runtime
                    .controller()
                    .hosts()
                    .iter()
                    .find(|candidate| candidate.id == explicit_id)
                    .cloned()
                else {
                    let _ =
                        reply.send(Err(ControlError::Core(CoreError::UnknownHost(explicit_id))));
                    return;
                };
                found
            }
            None => {
                let default_id = &self.tickets.config.default_host;
                let Some(found) = self
                    .runtime
                    .controller()
                    .hosts()
                    .iter()
                    .find(|candidate| &candidate.id == default_id)
                    .or_else(|| self.runtime.controller().hosts().first())
                    .cloned()
                else {
                    let _ = reply.send(Err(ControlError::Core(CoreError::UnknownHost(
                        default_id.clone(),
                    ))));
                    return;
                };
                found
            }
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
        let agent_command = agent.unwrap_or_else(|| self.tickets.resolved_default_agent());
        let plan = match plan_worktree_dispatch_with_registry(
            &DispatchRequest {
                ticket: record,
                host_id: host.id.clone(),
                repo_root,
                agent_command,
            },
            &self.tickets.config.agents,
            false,
        ) {
            Ok(plan) => plan,
            Err(err) => {
                let _ = reply.send(Err(ControlError::Core(err)));
                return;
            }
        };

        self.in_flight_dispatches.insert(plan.ticket_id.clone());
        let tracked_ticket_id = plan.ticket_id.clone();

        cx.spawn(async move |this, cx| {
            let background_plan = plan.clone();
            let background_host = host.clone();
            let worktree_result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                prepare_worktree_for_host(&background_plan, &background_host)
            })
            .await;

            let update_outcome = this.update(cx, |shell, cx| {
                shell.in_flight_dispatches.remove(&tracked_ticket_id);
                if timed_out.load(Ordering::SeqCst) {
                    // Caller already timed out; abort before spawning a Session or claiming the issue.
                    return;
                }
                match worktree_result {
                    Ok(_) => match shell.finish_dispatched_session(&plan, &host, cx) {
                        Ok(session_id) => {
                            cx.notify();
                            let _ = reply.send(Ok(serialize_dispatch_result(session_id, &plan)));
                        }
                        Err(err) => {
                            let _ = reply.send(Err(ControlError::Core(err)));
                        }
                    },
                    Err(err) => {
                        let _ = reply.send(Err(ControlError::Core(err)));
                    }
                }
            });
            if update_outcome.is_err() {
                let _ = reply.send(Err(ControlError::ExecutionFailed(
                    "OwO Mux window closed during dispatch_ticket".into(),
                )));
            }
        })
        .detach();
    }

    /// Resets transient view state via `finish_session_focus_change`, clears terminal selection, and activates the OwO Mux window or external app if requested (`RULE-027`).
    pub(super) fn finish_control_focus_transition(
        &mut self,
        active_changed: bool,
        activate: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), ControlError> {
        self.pending_terminal_focus = true;
        self.center_terminal_pane
            .update(cx, |pane, _| pane.selection.clear());
        let action = resolve_focus_activation_action(self.runtime.controller(), activate);
        self.finish_session_focus_change(
            active_changed,
            None,
            matches!(action, FocusActivationAction::ActivateExternalApp(_)),
            cx,
        );
        if matches!(action, FocusActivationAction::ActivateOwOMuxWindow) {
            self.activate_foreground_window(cx)?;
        }
        Ok(())
    }

    /// Projects current live cockpit settings and ambient bar state into a `SettingsStateSnapshot` (`RULE-027`).
    pub(super) fn settings_state_snapshot(&self) -> SettingsStateSnapshot {
        let controller = self.runtime.controller();
        SettingsStateSnapshot {
            theme_preset: self.theme_preset,
            custom_palette_id: self.custom_palette_id.clone(),
            attention_color: self.app_settings.attention_color,
            effective_attention_color: self.theme_colors.status_attention,
            icon_pack: self.buddies.controller.active_pack(),
            active_custom_buddy_id: self
                .buddies
                .controller
                .active_custom_buddy_id()
                .map(str::to_string),
            show_inline_buddies: controller.is_panel_visible(PanelSlot::BuddiesSliver),
            default_sidebar_mode: self.app_settings.default_sidebar_mode,
            terminal_font_size_px: clamp_terminal_font_size_px(
                self.app_settings.terminal.font_size_px,
            ),
            terminal: self.app_settings.terminal.sanitized(),
            ambient_visible: self.ambient_sliver.is_visible(),
            ambient_preset: self.ambient_sliver.preset(),
            custom_ambient_id: self.ambient_sliver.custom_ambient_id().map(str::to_string),
            dangerously_skip_permissions: self.app_settings.dangerously_skip_permissions,
            confirm_close_session: self.app_settings.confirm_close_session,
            keep_alive_enabled: self.keep_alive.is_enabled(),
            debug_mode: self.app_settings.debug_mode,
            notifications: self.app_settings.notifications,
            status_bar: self.app_settings.status_bar,
            session_override_count: controller
                .sessions()
                .iter()
                .filter(|session| self.buddies.controller.has_sprite_override(session.id))
                .count(),
            speak_tab_mode: self.app_settings.speak_tab_mode,
            control_tile_hidden: self.app_settings.control_tile_hidden,
            active_local_pack_id: self
                .buddies
                .controller
                .active_local_pack_id()
                .map(str::to_string),
            installed_addons: OwOAddonId::ALL
                .into_iter()
                .filter(|addon| self.addons_state.is_installed(*addon))
                .collect(),
        }
    }

    /// Projects current open overlays, modals, Sidebar mode, and right-drawer tab into a `UiStateSnapshot` (`RULE-027`).
    pub(super) fn ui_state_snapshot(&self, _cx: &App) -> UiStateSnapshot {
        let (settings_open, settings_tab) = mux_settings_ui_state(self.runtime.controller());
        let kanban_open =
            is_built_in_surface_active(self.runtime.controller(), MuxBuiltInSurface::Kanban);
        let ambient_picker_open =
            is_built_in_surface_active(self.runtime.controller(), MuxBuiltInSurface::Ambient);
        let session_tracker_open = is_built_in_surface_active(
            self.runtime.controller(),
            MuxBuiltInSurface::SessionTracker,
        );
        UiStateSnapshot {
            settings_open,
            settings_tab,
            kanban_open,
            ticket_detail_id: kanban_open
                .then(|| self.selected_kanban_ticket_id.clone())
                .flatten(),
            command_palette_open: self.command_palette.is_some(),
            icon_picker_open: self.buddy_picker.is_some(),
            ambient_picker_open,
            system_monitor_open: is_built_in_surface_active(
                self.runtime.controller(),
                MuxBuiltInSurface::SystemMonitor,
            ),
            session_tracker_open,
            runbook_popover_ticket_id: self.tickets.active_runbook_popover_ticket_id().cloned(),
            debug_hud_open: self.debug_hud_open,
            sidebar_mode: self.sidebar_mode,
            right_tab: self.runtime.controller().active_right_drawer_tab(),
        }
    }

    /// Captures the target GPUI window in-process via macOS Metal (`CAMetalLayer`) outside any active `AppCell` borrow
    /// and writes the resulting PNG atomically with `0o600` permissions (`PROG-064`).
    pub(super) fn execute_control_capture_screenshot(
        &mut self,
        window_target: ScreenshotWindow,
        open: bool,
        output: Option<String>,
        reply: mpsc::SyncSender<Result<JsonValue, ControlError>>,
        timed_out: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) {
        let main_window_handle = self.window_handle;
        let opened_settings_now = window_target == ScreenshotWindow::Settings
            && !mux_settings_ui_state(self.runtime.controller()).0;
        if opened_settings_now {
            if !open {
                let _ = reply.send(Err(ControlError::ExecutionFailed(
                    "Settings is not open; pass `--open` (or `open: true`) or run `owo-mux ctl ui settings open` first".into(),
                )));
                return;
            }
            if let Err(err) = self.open_mux_settings_session(None, None, cx) {
                let _ = reply.send(Err(ControlError::Core(err)));
                return;
            }
        }
        cx.spawn(async move |_this, cx| {
            if timed_out.load(Ordering::SeqCst) {
                return;
            }
            let resolved_path =
                match control_socket::plan_screenshot_output_path(window_target, output.as_deref())
                {
                    Ok(path) => path,
                    Err(err) => {
                        let _ = reply.send(Err(err));
                        return;
                    }
                };

            if opened_settings_now {
                cx.background_executor()
                    .timer(SETTINGS_CAPTURE_READY_DELAY)
                    .await;
                if timed_out.load(Ordering::SeqCst) {
                    return;
                }
            }

            let target_info: Result<(*mut std::ffi::c_void, Option<u32>), ControlError> = cx
                .update(|cx| {
                    let inner = main_window_handle
                        .update(cx, |_, window, _| {
                            window.refresh();
                            let ns_view = macos_capture::extract_ns_view_ptr(window)?;
                            let cg_window_id = macos_window::cg_window_id_from_window(window);
                            Ok::<_, CoreError>((ns_view, cg_window_id))
                        })
                        .map_err(|err| {
                            ControlError::ExecutionFailed(format!(
                                "failed to access `{}` window for capture: {err}",
                                window_target.as_str()
                            ))
                        })?;
                    inner.map_err(ControlError::Core)
                })
                .unwrap_or_else(|err| {
                    Err(ControlError::ExecutionFailed(format!(
                        "GPUI app context unavailable during screenshot capture: {err}"
                    )))
                });

            let result = match target_info {
                Ok((ns_view, cg_window_id)) => match macos_capture::capture_ns_view_png(ns_view) {
                    Ok(captured) => control_socket::write_captured_png_atomically(
                        &resolved_path,
                        &captured.png_bytes,
                    )
                    .map(|bytes| {
                        let mut out = BTreeMap::new();
                        out.insert(
                            "window".into(),
                            JsonValue::String(window_target.as_str().into()),
                        );
                        out.insert(
                            "window_id".into(),
                            cg_window_id
                                .map(|id| JsonValue::Integer(i64::from(id)))
                                .unwrap_or(JsonValue::Null),
                        );
                        out.insert(
                            "path".into(),
                            JsonValue::String(resolved_path.path.display().to_string()),
                        );
                        out.insert(
                            "bytes".into(),
                            JsonValue::Integer(i64::try_from(bytes).unwrap_or(i64::MAX)),
                        );
                        out.insert(
                            "width".into(),
                            JsonValue::Integer(i64::from(captured.width)),
                        );
                        out.insert(
                            "height".into(),
                            JsonValue::Integer(i64::from(captured.height)),
                        );
                        out.insert("backend".into(), JsonValue::String("metal".into()));
                        JsonValue::Object(out)
                    }),
                    Err(err) => Err(ControlError::Core(err)),
                },
                Err(err) => Err(err),
            };
            let _ = reply.send(result);
        })
        .detach();
    }

    /// Projects the main window's `CGWindowID`, repeated as `settings_window_id` while the `mux` Settings Session is open (`RULE-027`).
    pub(super) fn windows_state_snapshot(&self, _cx: &App) -> WindowsStateSnapshot {
        WindowsStateSnapshot {
            main_window_id: self.main_window_id,
            settings_window_id: self
                .main_window_id
                .filter(|_| mux_settings_ui_state(self.runtime.controller()).0),
        }
    }

    /// Executes synchronous `ControlCommand::NavigateUi` targets.
    pub(super) fn execute_sync_navigate_ui(
        &mut self,
        target: UiNavigationTarget,
        cx: &mut Context<Self>,
    ) -> (Result<JsonValue, ControlError>, bool) {
        let target_name = target.target_wire_name();
        let action_name = target.action_wire_name();
        match target {
            UiNavigationTarget::Settings { open, tab } => {
                let outcome = if open {
                    self.open_mux_settings_session(tab, None, cx).map(|_| ())
                } else {
                    mux_settings_session_ids(self.runtime.controller())
                        .into_iter()
                        .try_for_each(|id| self.close_session_inner(id, None, false, cx))
                };
                if let Err(err) = outcome {
                    return (Err(ControlError::Core(err)), true);
                }
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::Kanban { open } => {
                if open {
                    self.selected_kanban_ticket_id = None;
                    if let Err(err) = self.open_tickets_kanban_inner(None, cx) {
                        return (Err(ControlError::Core(err)), true);
                    }
                } else if let Err(err) = self.close_tickets_kanban_inner(cx) {
                    return (Err(ControlError::Core(err)), true);
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::TicketDetail { open, ticket_id } => {
                if open {
                    let Some(id) = ticket_id else {
                        return (
                            Err(ControlError::InvalidParams {
                                tool: "navigate_ui".into(),
                                message: "missing required `ticket_id` for ticket_detail open"
                                    .into(),
                            }),
                            false,
                        );
                    };
                    let Some(record) = self
                        .tickets
                        .records
                        .iter()
                        .find(|candidate| candidate.id == id)
                        .cloned()
                    else {
                        return (Err(ControlError::Core(CoreError::UnknownTicket(id))), false);
                    };
                    if let Err(err) = self.open_ticket_detail_inner(record, None, cx) {
                        return (Err(ControlError::Core(err)), true);
                    }
                } else {
                    self.tickets.dismiss_runbook_popover();
                    self.selected_kanban_ticket_id = None;
                    let _ = self.push_built_in_webview_snapshot_if_active(true);
                    self.reschedule_deadline_timer(cx);
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::CommandPalette { open, query } => {
                if open {
                    self.open_command_palette_inner(query, cx);
                } else {
                    self.close_command_palette_state();
                    self.reschedule_deadline_timer(cx);
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::IconPicker { open, session_id } => {
                if open {
                    let target_id = match resolve_target_session_id(
                        self.runtime.controller(),
                        session_id,
                        "no active session for icon picker",
                    ) {
                        Ok(id) => id,
                        Err(err) => return (Err(err), false),
                    };
                    self.close_full_window_modals_immediately(cx);
                    self.dismiss_transient_overlays(cx);
                    let row_index = self
                        .runtime
                        .controller()
                        .sessions()
                        .iter()
                        .position(|session| session.id == target_id)
                        .unwrap_or(0);
                    let anchor_y_px = 96.0 + (row_index as f32) * 56.0;
                    let initial_pack = active_builtin_icon_for_session(
                        self.runtime.controller(),
                        &self.buddies.controller,
                        target_id,
                    )
                    .map_or_else(|| self.buddies.controller.active_pack(), BuddyIconId::pack);
                    self.buddy_picker = Some(BuddyCharacterPickerState {
                        session_id: target_id,
                        anchor_y_px,
                        selected_pack: initial_pack,
                        custom_tab_selected: false,
                        selected_local_pack_id: None,
                    });
                    self.dismiss_artifact_hover_preview_internal();
                    self.reschedule_deadline_timer_if_sooner(cx);
                } else {
                    self.buddy_picker = None;
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::AmbientPicker { open } => {
                let result = if open {
                    self.open_ambient_picker_inner(None, cx)
                } else {
                    self.close_ambient_picker_inner(cx)
                };
                if let Err(err) = result {
                    return (Err(ControlError::Core(err)), true);
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::SystemMonitor { open } => {
                let result = if open {
                    self.open_system_monitor_inner(None, cx)
                } else {
                    self.close_system_monitor_inner(cx)
                };
                if let Err(err) = result {
                    return (Err(ControlError::Core(err)), true);
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::SessionTracker { open } => {
                let nav_result = if open {
                    self.open_session_tracker_inner(None, cx)
                } else {
                    self.close_session_tracker_inner(cx)
                };
                if let Err(err) = nav_result {
                    return (Err(ControlError::Core(err)), true);
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::DebugHud { open } => {
                if !self.app_settings.debug_mode {
                    return (
                        Err(ControlError::ExecutionFailed(
                            DEBUG_MODE_REQUIRED_ERROR.into(),
                        )),
                        false,
                    );
                }
                self.set_debug_hud_open(open, cx);
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::RunbookPopover { open, ticket_id } => {
                if open {
                    let Some(id) = ticket_id else {
                        return (
                            Err(ControlError::InvalidParams {
                                tool: "navigate_ui".into(),
                                message: "missing required `ticket_id` for runbook_popover open"
                                    .into(),
                            }),
                            false,
                        );
                    };
                    let Some(record) = self
                        .tickets
                        .records
                        .iter()
                        .find(|candidate| candidate.id == id)
                        .cloned()
                    else {
                        return (Err(ControlError::Core(CoreError::UnknownTicket(id))), false);
                    };
                    self.sidebar_rename = None;
                    self.sidebar_drag = None;
                    self.close_button_hold = None;
                    self.sidebar_context_menu = None;
                    self.buddy_picker = None;
                    let _ = self.dismiss_all_terminal_context_menus(cx);
                    self.dismiss_artifact_hover_preview_internal();
                    if !self.tickets.open_runbook_popover(
                        &record,
                        DEFAULT_RUNBOOK_POPOVER_ANCHOR_X_PX,
                        DEFAULT_RUNBOOK_POPOVER_ANCHOR_Y_PX,
                    ) {
                        return (
                            Err(ControlError::InvalidParams {
                                tool: "navigate_ui".into(),
                                message: format!("ticket `{id}` has no runbook step label"),
                            }),
                            false,
                        );
                    }
                } else {
                    self.tickets.dismiss_runbook_popover();
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::SidebarMode(mode) => {
                if !self.set_sidebar_mode(mode, cx) {
                    let message = self
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "failed to update sidebar mode".into());
                    return (Err(ControlError::ExecutionFailed(message)), false);
                }
                self.pending_terminal_focus = true;
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::RightTab(tab) => {
                if tab == RightDrawerTab::Transcripts && !self.effective_speak_transcripts_enabled()
                {
                    return (
                        Err(ControlError::ExecutionFailed(
                            "OwO Speak Dictation tile is disabled (re-enable in Settings or set speak_tab_mode = auto)".into(),
                        )),
                        false,
                    );
                }
                if let Err(err) = self.runtime.select_right_drawer_tab(tab) {
                    return (Err(ControlError::Core(err)), false);
                }
                self.active_context_override = None;
                self.pending_terminal_focus = true;
                self.last_error = None;
                self.sync_right_drawer_side_effects(cx);
                if tab == RightDrawerTab::Transcripts && self.should_probe_speak_bridge() {
                    self.refresh_speak_transcripts_inner(false, false, cx);
                    self.reschedule_deadline_timer_if_sooner(cx);
                }
                cx.notify();
                let ui = self.ui_state_snapshot(cx);
                let windows = self.windows_state_snapshot(cx);
                (
                    Ok(serialize_navigate_ui_payload(
                        target_name,
                        action_name,
                        &ui,
                        &windows,
                    )),
                    true,
                )
            }
            UiNavigationTarget::BorderlessFullScreen { .. } => (
                Err(ControlError::ExecutionFailed(
                    "borderless_fullscreen must run on the async window dispatcher".into(),
                )),
                false,
            ),
        }
    }
}
