use super::*;

impl CockpitShell {
    /// Returns `true` while the `⌘S` System Monitor WebView Session is actively polling `host_id` at 1 Hz.
    pub(super) fn is_system_monitor_polling_host(&self, host_id: &HostId) -> bool {
        self.system_monitor_poll_task.is_some()
            && self
                .system_monitor
                .as_ref()
                .is_some_and(|monitor| monitor.selected_host_id() == host_id)
    }

    /// Opens OwO Mux Settings in the `mux` webview Session for every settings entry point (menu, Cmd+,, toasts, palette).
    pub(crate) fn open_mux_settings(
        &mut self,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = self.open_mux_settings_session(None, window.as_deref_mut(), cx) {
            self.set_last_error("cockpit.webviews", err.to_string());
        }
        if let Some(window) = window {
            self.focus_center_terminal(window, cx);
        }
        cx.notify();
    }

    /// Focuses or opens the `mux` Settings webview Session on route `#/<tab>`, closing `mux` Sessions on other routes.
    pub(super) fn open_mux_settings_session(
        &mut self,
        tab: Option<SettingsTab>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<SessionId, CoreError> {
        self.refresh_local_addon_statuses(cx);
        let (target, stale) = plan_mux_settings_open(self.runtime.controller(), tab);
        for id in stale {
            self.close_session_inner(id, None, false, cx)?;
        }
        self.open_ui_webview_session(target, window, cx)
            .map(|(session_id, _)| session_id)
    }

    /// Focuses the `owo ui` webview Session for `target`, creating it when none is open; returns the
    /// Session and whether it was created.
    pub(super) fn open_ui_webview_session(
        &mut self,
        target: OwOUiWebViewTarget,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<(SessionId, bool), CoreError> {
        let previous_active = self.runtime.controller().active_session_id();
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        let (session_id, created) = self.runtime.open_webview_session(target)?;
        let active_changed = created || previous_active != Some(session_id);
        self.finish_session_focus_change(active_changed, window, false, cx);
        if !active_changed && let Err(err) = self.center_webview.reload_if_owo_ui_offline() {
            self.set_last_error("cockpit.webviews", err.to_string());
        }
        self.notify_panels(
            PanelDirtyMask::SIDEBAR
                .union(PanelDirtyMask::TERMINAL)
                .union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
        Ok((session_id, created))
    }

    /// Couples the right-hand Agent Driver terminal when a unified Browser (`WKWebView`) session is active
    /// without clobbering `active_context_override`, so returning to a PTY session restores the user's prior tab.
    pub(super) fn sync_coupled_agent_driver_for_browser_session(&mut self, cx: &mut Context<Self>) {
        let is_browser = !self.center_webview.is_terminal();
        let drawer_open = self.runtime.controller().active_right_drawer_tab().is_some();
        if is_browser && drawer_open && self.runtime.controller().helper_session_id().is_none() {
            let _ = self.ensure_docked_helper_session_inner(None, cx);
        }
        self.sync_terminal_drop_bridge_acceptance(cx);
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
    }

    /// Resolves the human-readable title of the active Unified Browser (`WKWebView`) session, if any.
    pub(super) fn active_coupled_browser_session_title(&self) -> Option<String> {
        if self.center_webview.is_terminal() {
            return None;
        }
        if let Some(title) = self
            .center_webview
            .active_browser_title()
            .map(str::trim)
            .filter(|title| !title.is_empty())
        {
            return Some(title.to_string());
        }
        if let Some(title) = self
            .runtime
            .controller()
            .active_session_id()
            .and_then(|id| self.runtime.controller().session(id))
            .map(|session| session.title.trim())
            .filter(|title| !title.is_empty())
        {
            return Some(title.to_string());
        }
        Some(self.center_webview.active_view().title().to_string())
    }

    /// Renders the collapsible Context Drawer (or a zero-width empty element when hidden) inside `RightDrawerPanelView` for `AnyView::cached` isolation.
    pub(super) fn render_right_drawer_panel_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        for retired in self.artifact_snapshot_cache.drain_droppable_images() {
            cx.drop_image(retired, Some(window));
        }
        let viewport_width_px = f32::from(window.viewport_size().width);
        let sidebar_width_px = self.effective_sidebar_width_px(viewport_width_px);
        let active_right_tab = self.runtime.controller().active_right_drawer_tab();
        let right_layout = resolve_right_drawer_layout_widths(
            &self.right_drawer_resize,
            active_right_tab,
            viewport_width_px,
            sidebar_width_px,
        );
        let Some((active_tab, drawer_width_px)) =
            active_right_tab.zip(right_layout.open_drawer_width_px)
        else {
            self.dismiss_artifact_hover_preview_internal();
            return div().w_0().h_0().into_any_element();
        };
        let wasm_plugins = self.context_drawer_wasm_plugin_summaries();
        let dictation_visible = self.effective_speak_transcripts_enabled();
        let active_plugin = resolve_active_context_plugin(
            active_tab,
            self.active_context_override.as_ref(),
            dictation_visible,
            &wasm_plugins,
        );
        let coupled_session_title = self.active_coupled_browser_session_title();
        let coupled_agent_label = coupled_session_title.as_ref().map(|_| {
            self.runtime
                .controller()
                .helper_session_id()
                .and_then(|id| self.runtime.controller().session(id))
                .and_then(|session| session.agent_profile.clone())
                .unwrap_or_else(|| self.resolved_helper_agent_and_model().0)
        });
        let coupled_driver = coupled_session_title
            .as_deref()
            .zip(coupled_agent_label.as_deref())
            .map(|(session_title, agent_label)| CoupledBrowserDriverProps {
                agent_label,
                session_title,
            });
        let viewport_height_px = f32::from(window.viewport_size().height);
        let status_bar_height_px = if self.app_settings.status_bar.visible {
            STATUS_BAR_HEIGHT_PX
        } else {
            0.0
        };
        let drawer_body_width_px =
            (drawer_width_px - crate::theme::RIGHT_DRAWER_DIVIDER_WIDTH_PX).max(0.0);
        let drawer_body_height_px =
            (viewport_height_px - crate::theme::PANEL_HEADER_HEIGHT_PX - status_bar_height_px)
                .max(0.0);
        let preview_layout =
            compute_artifact_preview_layout(drawer_body_width_px, drawer_body_height_px);
        let preview_matches_open_session =
            self.artifact_hover_preview
                .active_preview()
                .is_none_or(|active| {
                    self.runtime
                        .controller()
                        .session(active.key.session_id)
                        .is_some()
                });
        if coupled_driver.is_some()
            || active_plugin != ContextPluginId::Artifacts
            || !self.can_show_artifact_hover_preview()
            || !preview_matches_open_session
        {
            self.dismiss_artifact_hover_preview_internal();
        }
        let preview = (coupled_driver.is_none()
            && active_plugin == ContextPluginId::Artifacts
            && self.can_show_artifact_hover_preview())
        .then(|| self.artifact_hover_preview.active_preview())
        .flatten()
        .map(|active| ArtifactPreviewProps {
            title: active.title.as_str(),
            status: &active.status,
            layout: preview_layout,
        });
        let now_ms = self.elapsed_ms();
        let tickets_subtitle = self.tickets.current_repo.as_ref().map(RepoSlug::name);
        let (all_artifacts, artifacts_count) =
            if coupled_driver.is_none() && active_plugin == ContextPluginId::Artifacts {
                let all = self.runtime.all_discovered_artifacts();
                self.artifact_section_collapse
                    .prune_closed(self.runtime.controller().sessions());
                (all, 0)
            } else {
                (Vec::new(), self.runtime.total_discovered_artifact_count())
            };
        let controller = self.runtime.controller();
        render_right_drawer(
            controller,
            RightDrawerProps {
                active_plugin,
                coupled_driver,
                dictation_visible,
                helper_panel: HelperPanelProps {
                    pane: self.helper_terminal_pane.clone(),
                },
                addons: &self.addons_state,
                width_px: drawer_width_px,
                is_resizing: self.right_drawer_resize.is_dragging(),
                tickets: &self.tickets,
                tickets_subtitle,
                now_ms,
                artifact_list: ArtifactListProps {
                    items: &all_artifacts,
                    section_collapse: &self.artifact_section_collapse,
                    local_host_id: self.runtime.local_host_id(),
                    loading_status: self.remote_artifact_fetch.in_flight_label(),
                    error_message: self.artifact_panel.error_message(),
                    show_configure_hosts: self.artifact_panel.show_configure_hosts(),
                    preview,
                    sharing_keys: &self.in_flight_artifact_shares,
                    is_refreshing: self.is_artifacts_refreshing(),
                },
                artifacts_count,
                transcripts: &self.transcripts_panel,
                wasm_plugins: &wasm_plugins,
            },
            self.theme_colors,
            cx,
        )
        .into_any_element()
    }

    /// Routes `browser.navigate` across `owo-ui://`, `owo-mux://`, `http(s)://`, `about:blank`, and local HTML/WASM paths.
    pub(super) fn browser_navigate_url(
        &mut self,
        url: String,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<JsonValue, CoreError> {
        let trimmed = url.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("owo-ui://") {
            let (surface, route) = owo_mux_core::parse_owo_ui_request_target(trimmed)?;
            let stripped = route
                .strip_prefix(&format!("/{}", surface.as_str()))
                .unwrap_or("")
                .trim_start_matches('/');
            let target = OwOUiWebViewTarget::new(
                surface,
                (!stripped.is_empty()).then_some(stripped),
            )?;
            let (session_id, _) = self.open_ui_webview_session(target, None, cx)?;
            self.sync_coupled_agent_driver_for_browser_session(cx);
            let mut out = BTreeMap::new();
            out.insert("ok".into(), JsonValue::Bool(true));
            out.insert("url".into(), JsonValue::String(trimmed.to_string()));
            out.insert(
                "session_id".into(),
                owo_mux_core::session_id_to_json(session_id),
            );
            return Ok(JsonValue::Object(out));
        }
        if lower.starts_with("owo-mux://") {
            let surface = owo_mux_core::parse_owo_mux_request_surface(trimmed)?;
            let (session_id, _) = self.open_built_in_webview_session(surface, None, cx)?;
            self.sync_coupled_agent_driver_for_browser_session(cx);
            let mut out = BTreeMap::new();
            out.insert("ok".into(), JsonValue::Bool(true));
            out.insert("url".into(), JsonValue::String(trimmed.to_string()));
            out.insert(
                "session_id".into(),
                owo_mux_core::session_id_to_json(session_id),
            );
            return Ok(JsonValue::Object(out));
        }
        let payload = self.center_webview.browser_navigate(url, title)?;
        self.sync_coupled_agent_driver_for_browser_session(cx);
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |shell, _| {
                    shell.center_webview.ensure_mounted_for_window(window);
                });
            });
        })
        .detach();
        self.notify_panels(
            PanelDirtyMask::SIDEBAR
                .union(PanelDirtyMask::TERMINAL)
                .union(PanelDirtyMask::RIGHT_DRAWER)
                .union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
        cx.notify();
        Ok(payload)
    }

    /// Focuses the built-in `owo-mux://` webview Session for `surface`, creating it when none is open;
    /// returns the Session and whether it was created.
    pub(crate) fn open_built_in_webview_session(
        &mut self,
        surface: MuxBuiltInSurface,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<(SessionId, bool), CoreError> {
        let previous_active = self.runtime.controller().active_session_id();
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        let (session_id, created) = self.runtime.open_built_in_webview_session(surface)?;
        self.finish_session_focus_change(
            created || previous_active != Some(session_id),
            window,
            false,
            cx,
        );
        self.notify_panels(
            PanelDirtyMask::SIDEBAR
                .union(PanelDirtyMask::TERMINAL)
                .union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
        Ok((session_id, created))
    }

    /// Builds the live JSON state snapshot pushed to an active built-in `owo-mux://` WebView surface.
    pub(super) fn built_in_webview_snapshot(&mut self, surface: MuxBuiltInSurface) -> JsonValue {
        if surface == MuxBuiltInSurface::Kanban {
            let now_ms = self.elapsed_ms();
            let controller = self.runtime.controller();
            let watched_repo_count = self.tickets.watched_repos().len();
            let status_bar =
                project_panel_tickets_status_bar(&self.tickets, watched_repo_count, now_ms);
            let linked_sessions = controller.linked_sessions_by_ticket();
            let columns = self.tickets.kanban_columns(controller).clone();
            return build_kanban_webview_snapshot(&KanbanSnapshotInput {
                theme: self.theme_preset.as_str(),
                columns: &columns,
                records: &self.tickets.records,
                sessions: controller.sessions(),
                linked_sessions: &linked_sessions,
                filter: self.tickets.effective_filter(),
                current_repo: self.tickets.current_repo.as_ref(),
                watched_repo_count,
                status_bar: &status_bar,
                loading: self.tickets.loading,
                status_error: self.tickets.status_error.as_deref(),
                config_error: self.tickets.config_error.as_deref(),
                dispatch_notice: self.tickets.dispatch_notice.as_deref(),
                selected_ticket_id: self.selected_kanban_ticket_id.as_ref(),
            });
        }
        if surface == MuxBuiltInSurface::Ambient {
            let custom_ambients: Vec<CustomAmbientSummary<'_>> = self
                .assets
                .ambients()
                .values()
                .map(|spec| CustomAmbientSummary {
                    id: spec.id.as_str(),
                    label: spec.label.as_str(),
                })
                .collect();
            return build_ambient_webview_snapshot(&AmbientSnapshotInput {
                theme: self.theme_preset.as_str(),
                visible: self.ambient_sliver.is_visible(),
                active_preset: self.ambient_sliver.preset(),
                active_custom_id: self.ambient_sliver.custom_ambient_id(),
                custom_ambients: &custom_ambients,
            });
        }
        if surface == MuxBuiltInSurface::SessionTracker {
            let live_sessions = self.live_sessions_by_tmux_pane();
            let unattached = self.unattached_live_panes_excluding(&live_sessions);
            let now_epoch_ms = self.session_tracker_epoch_ms();
            let controller = self.runtime.controller();
            let folder_names: HashMap<String, String> = controller
                .folders()
                .iter()
                .map(|folder| (folder.id.clone(), folder.name.clone()))
                .collect();
            let workspaces = default_workspace_presets_dir()
                .and_then(|dir| list_workspace_presets(&dir).ok())
                .unwrap_or_default();
            return build_session_tracker_webview_snapshot(&SessionTrackerSnapshotInput {
                theme: self.theme_preset.as_str(),
                sessions: controller.sessions(),
                active_session_id: controller.active_session_id(),
                folder_names: &folder_names,
                unattached_panes: &unattached,
                history_entries: self.session_history.entries(),
                live_sessions_by_pane: &live_sessions,
                workspaces: &workspaces,
                now_epoch_ms,
            });
        }
        if surface == MuxBuiltInSurface::SystemMonitor {
            let controller = self.runtime.controller();
            let connection_statuses = self.build_host_connection_statuses();
            let hosts: Vec<SystemMonitorHostSummary> = controller
                .hosts()
                .iter()
                .map(|host| {
                    let status = connection_statuses.get(&host.id).cloned().unwrap_or(
                        if matches!(host.kind, HostKind::Local) {
                            HostConnectionStatus::Local
                        } else {
                            HostConnectionStatus::Disconnected
                        },
                    );
                    SystemMonitorHostSummary {
                        id: host.id.clone(),
                        label: host.label.clone(),
                        connection_status: status,
                    }
                })
                .collect();
            let selected_host_id = self
                .system_monitor
                .as_ref()
                .map(|m| m.selected_host_id().clone())
                .unwrap_or_else(|| self.runtime.local_host_id().clone());
            let snapshot = self
                .system_monitor
                .as_ref()
                .and_then(|m| m.selected_snapshot())
                .or_else(|| self.last_system_metrics_by_host.get(&selected_host_id));
            let error = self
                .system_monitor
                .as_ref()
                .and_then(|m| m.selected_error());
            let loading = self
                .system_monitor
                .as_ref()
                .is_some_and(SystemMonitorState::is_loading);
            let keep_alive_summary = self
                .keep_alive
                .summary(controller.hosts(), controller.sessions());
            let keep_alive_awake_secs = self
                .keep_alive_enabled_since
                .map(|since| since.elapsed().as_secs());
            return build_system_monitor_webview_snapshot(&SystemMonitorSnapshotInput {
                theme: self.theme_preset.as_str(),
                selected_host_id: &selected_host_id,
                hosts: &hosts,
                snapshot,
                error,
                loading,
                keep_alive_summary: &keep_alive_summary,
                keep_alive_awake_secs,
                sessions: controller.sessions(),
            });
        }
        let controller = self.runtime.controller();
        let mut root = BTreeMap::new();
        root.insert("surface".into(), surface.to_json());
        root.insert(
            "theme".into(),
            JsonValue::String(self.theme_preset.as_str().to_string()),
        );
        root.insert(
            "active_session_id".into(),
            controller
                .active_session_id()
                .map_or(JsonValue::Null, owo_mux_core::session_id_to_json),
        );
        let sessions: Vec<JsonValue> = controller
            .sessions()
            .iter()
            .map(|session| {
                let mut item = BTreeMap::new();
                item.insert("id".into(), owo_mux_core::session_id_to_json(session.id));
                item.insert("title".into(), JsonValue::String(session.title.clone()));
                item.insert(
                    "host_id".into(),
                    JsonValue::String(session.host_id.as_str().to_string()),
                );
                item.insert(
                    "status".into(),
                    JsonValue::String(session.status.as_str().to_string()),
                );
                item.insert("is_webview".into(), JsonValue::Bool(session.is_webview()));
                JsonValue::Object(item)
            })
            .collect();
        root.insert("sessions".into(), JsonValue::Array(sessions));
        JsonValue::Object(root)
    }

    /// Pushes the current live state snapshot to the active built-in `owo-mux://` surface if one is open.
    /// Returns `true` when an error occurred and updated `self.last_error`.
    pub(super) fn push_built_in_webview_snapshot_if_active(&mut self, force: bool) -> bool {
        let Some(surface) = self.center_webview.active_view().built_in_surface() else {
            return false;
        };
        let snapshot = self.built_in_webview_snapshot(surface);
        if let Err(err) = self
            .center_webview
            .push_built_in_state_snapshot(&snapshot, force)
        {
            self.set_last_error("cockpit.webviews", err.to_string());
            return true;
        }
        false
    }

    /// Drains and dispatches validated JS -> Rust IPC messages from the active built-in `owo-mux://` surface.
    pub(super) fn drain_built_in_webview_messages(&mut self, cx: &mut Context<Self>) -> bool {
        let messages = self.center_webview.drain_ipc_messages();
        if messages.is_empty() {
            return false;
        }
        let Some(active_surface) = self.center_webview.active_view().built_in_surface() else {
            return false;
        };
        let mut changed = false;
        for message in messages {
            match message {
                BuiltInWebViewMessage::Ready { surface }
                | BuiltInWebViewMessage::RequestRefresh { surface } => {
                    if active_surface == surface {
                        changed |= self.push_built_in_webview_snapshot_if_active(true);
                    }
                }
                BuiltInWebViewMessage::FocusSession { session_id } => {
                    self.focus_session_from_built_in_webview(session_id, cx);
                    changed = true;
                }
                BuiltInWebViewMessage::CloseSurface { surface } => {
                    if active_surface == surface
                        && let Some(session_id) =
                            self.center_webview.active_view().webview_session_id()
                    {
                        if surface == MuxBuiltInSurface::Kanban {
                            self.selected_kanban_ticket_id = None;
                        }
                        if surface == MuxBuiltInSurface::Ambient
                            && self.ambient_sliver.clear_preview()
                        {
                            self.notify_panels(PanelDirtyMask::AMBIENT, cx);
                        }
                        if let Err(err) = self.close_session_inner(session_id, None, true, cx) {
                            self.set_last_error("cockpit.webviews", err.to_string());
                        }
                        self.pending_terminal_focus = true;
                        changed = true;
                    }
                }
                BuiltInWebViewMessage::Action {
                    surface: MuxBuiltInSurface::Kanban,
                    name,
                    payload,
                } if active_surface == MuxBuiltInSurface::Kanban => {
                    match KanbanWebViewAction::from_built_in_action(&name, &payload) {
                        Ok(action) => {
                            changed |= self.handle_kanban_webview_action(action, cx);
                        }
                        Err(err) => {
                            self.set_last_error("cockpit.webviews", err.to_string());
                            changed = true;
                        }
                    }
                }
                BuiltInWebViewMessage::Action {
                    surface: MuxBuiltInSurface::Ambient,
                    name,
                    payload,
                } if active_surface == MuxBuiltInSurface::Ambient => {
                    match AmbientWebViewAction::from_built_in_action(&name, &payload) {
                        Ok(action) => {
                            changed |= self.handle_ambient_webview_action(action, cx);
                        }
                        Err(err) => {
                            self.set_last_error("cockpit.webviews", err.to_string());
                            changed = true;
                        }
                    }
                }
                BuiltInWebViewMessage::Action {
                    surface: MuxBuiltInSurface::SessionTracker,
                    name,
                    payload,
                } if active_surface == MuxBuiltInSurface::SessionTracker => {
                    match SessionTrackerWebViewAction::from_built_in_action(&name, &payload) {
                        Ok(action) => {
                            changed |= self.handle_session_tracker_webview_action(action, cx);
                        }
                        Err(err) => {
                            self.set_last_error("cockpit.webviews", err.to_string());
                            changed = true;
                        }
                    }
                }
                BuiltInWebViewMessage::Action {
                    surface: MuxBuiltInSurface::SystemMonitor,
                    name,
                    payload,
                } if active_surface == MuxBuiltInSurface::SystemMonitor => {
                    match SystemMonitorWebViewAction::from_built_in_action(&name, &payload) {
                        Ok(action) => {
                            changed |= self.handle_system_monitor_webview_action(action, cx);
                        }
                        Err(err) => {
                            self.set_last_error("cockpit.webviews", err.to_string());
                            changed = true;
                        }
                    }
                }
                BuiltInWebViewMessage::Action { .. } => {}
            }
        }
        changed
    }

    /// Focuses `session_id` in response to a built-in `owo-mux://` WebView IPC message and restores GPUI keyboard focus.
    pub(super) fn focus_session_from_built_in_webview(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        let previous_active = self.runtime.controller().active_session_id();
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        if let Err(err) = self.runtime.focus_session(session_id) {
            self.set_last_error("cockpit.webviews", err.to_string());
        } else if let Some(surface_target) = self
            .runtime
            .controller()
            .session(session_id)
            .and_then(|session| session.external_app.as_ref())
            .and_then(|ext| ext.surface.clone())
        {
            if let Err(err) =
                self.open_external_app_surface_target(session_id, surface_target, None, cx)
            {
                self.finish_session_focus_change(
                    previous_active != Some(session_id),
                    None,
                    false,
                    cx,
                );
                self.set_last_error("cockpit.webviews", err.to_string());
            }
            self.pending_terminal_focus = true;
        } else {
            self.finish_session_focus_change(previous_active != Some(session_id), None, true, cx);
            self.pending_terminal_focus = true;
            self.notify_panels(
                PanelDirtyMask::SIDEBAR
                    .union(PanelDirtyMask::TERMINAL)
                    .union(PanelDirtyMask::SHELL_CHROME),
                cx,
            );
        }
    }

    /// Executes one validated [`KanbanWebViewAction`] received over the `owo-mux://kanban` JS bridge.
    pub(super) fn handle_kanban_webview_action(
        &mut self,
        action: KanbanWebViewAction,
        cx: &mut Context<Self>,
    ) -> bool {
        match action {
            KanbanWebViewAction::ToggleRepoScope => {
                let next_filter = if self.tickets.effective_filter() == TicketFilter::CurrentRepo {
                    TicketFilter::AllWatchedRepos
                } else {
                    TicketFilter::CurrentRepo
                };
                self.apply_ticket_filter(next_filter, cx);
                self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                let _ = self.push_built_in_webview_snapshot_if_active(true);
                true
            }
            KanbanWebViewAction::Refresh => {
                self.refresh_tickets(cx);
                let _ = self.push_built_in_webview_snapshot_if_active(true);
                true
            }
            KanbanWebViewAction::SelectTicket { ticket_id } => {
                if self.tickets.records.iter().any(|r| r.id == ticket_id) {
                    self.selected_kanban_ticket_id = Some(ticket_id);
                    let _ = self.push_built_in_webview_snapshot_if_active(true);
                    return true;
                }
                false
            }
            KanbanWebViewAction::CloseDetail => {
                if self.selected_kanban_ticket_id.take().is_some() {
                    let _ = self.push_built_in_webview_snapshot_if_active(true);
                    return true;
                }
                false
            }
            KanbanWebViewAction::DispatchTicket { ticket_id } => {
                if self
                    .tickets
                    .dispatch_launcher
                    .as_ref()
                    .is_some_and(|launcher| launcher.launching)
                {
                    return false;
                }
                let Some(record) = self
                    .tickets
                    .records
                    .iter()
                    .find(|candidate| candidate.id == ticket_id)
                    .cloned()
                else {
                    return false;
                };
                if let Some(&session_id) = self
                    .runtime
                    .controller()
                    .linked_sessions_by_ticket()
                    .get(&ticket_id)
                {
                    self.focus_session_from_built_in_webview(session_id, cx);
                    return true;
                }
                if !self
                    .runtime
                    .controller()
                    .is_panel_visible(PanelSlot::Tickets)
                {
                    if let Err(err) = self.runtime.toggle_panel(PanelSlot::Tickets) {
                        self.set_last_error("cockpit.webviews", err.to_string());
                        return true;
                    }
                    self.sync_right_drawer_side_effects(cx);
                }
                self.tickets
                    .open_dispatch_launcher(record, self.runtime.controller());
                self.pending_terminal_focus = true;
                self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                true
            }
            KanbanWebViewAction::OpenExternalUrl { url } => {
                self.open_safe_ticket_url(&url, cx);
                false
            }
        }
    }

    /// Executes one validated [`SystemMonitorWebViewAction`] received over the `owo-mux://system-monitor` JS bridge.
    pub(super) fn handle_system_monitor_webview_action(
        &mut self,
        action: SystemMonitorWebViewAction,
        cx: &mut Context<Self>,
    ) -> bool {
        match action {
            SystemMonitorWebViewAction::SelectHost { host_id } => {
                let host_registered = self
                    .runtime
                    .controller()
                    .hosts()
                    .iter()
                    .any(|host| host.id == host_id);
                if !host_registered {
                    return false;
                }
                self.select_system_monitor_host(host_id, cx);
                true
            }
            SystemMonitorWebViewAction::Refresh => {
                if let Some(monitor) = self.system_monitor.as_mut() {
                    monitor.mark_loading();
                }
                self.restart_system_monitor_poll_task(cx);
                let _ = self.push_built_in_webview_snapshot_if_active(true);
                true
            }
            SystemMonitorWebViewAction::ToggleKeepAlive => {
                self.toggle_keep_alive_setting(cx);
                true
            }
        }
    }

    /// Points Center Stage at the active Session's webview (or the Terminal), leaving an open artifact tab alone.
    pub(super) fn sync_center_stage_to_active_session(&mut self, cx: &mut Context<Self>) {
        if self.center_webview.active_view().artifact_path().is_some() {
            return;
        }
        let controller = self.runtime.controller();
        let desired = center_view_for_session(
            controller
                .active_session_id()
                .and_then(|id| controller.session(id)),
        );
        if &desired == self.center_webview.active_view() {
            self.push_built_in_webview_snapshot_if_active(false);
            return;
        }
        match desired {
            owo_mux_core::CenterStageView::WebViewSession { session_id, target } => {
                if let Err(err) = self.center_webview.show_webview_session(session_id, target) {
                    self.set_last_error("cockpit.webviews", err.to_string());
                }
            }
            owo_mux_core::CenterStageView::BuiltInWebViewSession {
                session_id,
                surface,
            } => {
                if let Err(err) = self
                    .center_webview
                    .show_built_in_webview_session(session_id, surface)
                {
                    self.set_last_error("cockpit.webviews", err.to_string());
                } else {
                    self.push_built_in_webview_snapshot_if_active(true);
                }
            }
            owo_mux_core::CenterStageView::Terminal
            | owo_mux_core::CenterStageView::Artifact { .. } => {
                self.center_webview.show_terminal();
            }
        }
        self.mark_pane_snapshot_dirty(TerminalPaneRole::Center, cx);
        self.sync_modal_webview_occlusion();
    }

    /// Shared center-stage terminal switch usable with or without a live GPUI `Window`.
    pub(super) fn show_terminal_keep_center_tabs_inner(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.center_webview.show_terminal() {
            self.mark_pane_snapshot_dirty(TerminalPaneRole::Center, cx);
            self.notify_panels(
                PanelDirtyMask::SIDEBAR
                    .union(PanelDirtyMask::TERMINAL)
                    .union(PanelDirtyMask::SHELL_CHROME),
                cx,
            );
        }
        if let Some(window) = window {
            self.focus_center_terminal(window, cx);
        }
        cx.notify();
    }

    /// Closes the active Center Stage artifact tab, or the active webview Session, from the header `×`.
    pub(crate) fn close_active_center_stage_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session_id) = self.center_webview.active_view().webview_session_id() {
            self.close_session_by_id(session_id, window, cx);
        } else if self.center_webview.close_active_tab() {
            self.mark_pane_snapshot_dirty(TerminalPaneRole::Center, cx);
            self.notify_panels(
                PanelDirtyMask::SIDEBAR
                    .union(PanelDirtyMask::TERMINAL)
                    .union(PanelDirtyMask::SHELL_CHROME),
                cx,
            );
        }
        self.focus_center_terminal(window, cx);
        cx.notify();
    }

    /// Reloads the active Center Stage `WKWebView` surface or local HTML artifact.
    pub(crate) fn reload_center_stage_view(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self.center_webview.reload() {
            self.set_last_error("cockpit.webviews", err.to_string());
        }
        cx.notify();
    }

    /// Syncs GPUI Center Stage viewport slot bounds into the pooled native `WKWebView` and preserves
    /// the live macOS `WKWebView` cursor across GPUI repaints while the OS pointer hovers the WebView.
    pub(crate) fn sync_center_stage_webview_bounds(
        &mut self,
        bounds: WebViewBounds,
        window: &mut Window,
    ) {
        self.center_webview.sync_bounds(bounds, window);
        let gpui_drag_active = self.right_drawer_resize.is_dragging()
            || self
                .sidebar_drag
                .as_ref()
                .is_some_and(|drag| drag.is_dragging);
        if !gpui_drag_active
            && let Some(style) = self
                .center_webview
                .cursor_style_to_preserve_at_live_pointer(bounds, window)
        {
            window.set_window_cursor_style(style);
            self.webview_cursor_preserved = true;
        } else {
            self.webview_cursor_preserved = false;
        }
    }

    /// Returns `true` when standard edit shortcuts (`Cmd+A/C/X/V`) should flow to the active native `WKWebView` instead of terminal selection/clipboard handlers.
    pub(crate) fn should_route_edit_shortcut_to_webview(&self, cx: &App) -> bool {
        !self.center_webview.is_terminal() && !self.is_docked_helper_focused(cx)
    }

    /// GPUI action handler opening or focusing the OwO Mux Settings WebView Session (`Cmd+,` / menu).
    pub(super) fn handle_open_settings(
        &mut self,
        _: &OpenSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_mux_settings(Some(window), cx);
    }

    /// GPUI action handler toggling the built-in multi-Host System Monitor WebView Session (`Cmd+S` / menu).
    pub(super) fn handle_toggle_system_monitor(
        &mut self,
        _: &ToggleSystemMonitor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_system_monitor(window, cx);
    }

    /// Toggles the built-in `owo-mux://system-monitor` WebView Session open/focused or closed (`Cmd+S`).
    pub(crate) fn toggle_system_monitor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if is_built_in_surface_active(self.runtime.controller(), MuxBuiltInSurface::SystemMonitor) {
            self.close_system_monitor(window, cx);
        } else {
            self.open_system_monitor(window, cx);
        }
    }

    /// Shared state transition opening/focusing the built-in `owo-mux://system-monitor` WebView Session (`RULE-027`).
    pub(super) fn open_system_monitor_inner(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        self.close_full_window_modals_immediately(cx);
        self.dismiss_transient_overlays(cx);
        self.end_all_pane_interactions(cx);
        if self.right_drawer_resize.end_drag() {
            self.artifact_panel.invalidate_bounds();
        }
        let controller = self.runtime.controller();
        let initial_host_id = controller
            .active_session_id()
            .and_then(|id| controller.session(id))
            .map(|session| session.host_id.clone())
            .unwrap_or_else(|| self.runtime.local_host_id().clone());
        self.ensure_system_monitor_state(initial_host_id);
        self.open_built_in_webview_session(MuxBuiltInSurface::SystemMonitor, window, cx)?;
        self.reschedule_deadline_timer(cx);
        Ok(())
    }

    /// Opens or focuses the built-in `owo-mux://system-monitor` WebView Session.
    pub(crate) fn open_system_monitor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = self.open_system_monitor_inner(Some(window), cx) {
            self.set_last_error("cockpit.webviews", err.to_string());
        }
        cx.notify();
    }

    /// Shared state transition closing any open `owo-mux://system-monitor` built-in WebView Session (`RULE-027`).
    pub(super) fn close_system_monitor_inner(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        for id in built_in_surface_session_ids(
            self.runtime.controller(),
            MuxBuiltInSurface::SystemMonitor,
        ) {
            self.close_session_inner(id, None, false, cx)?;
        }
        self.clear_system_monitor_state();
        self.sync_modal_webview_occlusion();
        self.reschedule_deadline_timer(cx);
        Ok(())
    }

    /// Closes any open `owo-mux://system-monitor` built-in WebView Session and restores terminal focus.
    pub(crate) fn close_system_monitor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = self.close_system_monitor_inner(cx) {
            self.set_last_error("cockpit.webviews", err.to_string());
        }
        self.focus_center_terminal(window, cx);
        cx.notify();
    }

    /// Ensures `self.system_monitor` is initialized (hydrating from `last_system_metrics_by_host` when cached).
    pub(super) fn ensure_system_monitor_state(&mut self, initial_host_id: HostId) {
        if self.system_monitor.is_none() {
            let mut monitor = SystemMonitorState::new(initial_host_id.clone());
            if let Some(cached) = self.last_system_metrics_by_host.get(&initial_host_id) {
                monitor.apply_snapshot(cached.clone());
            }
            self.system_monitor = Some(monitor);
        }
    }

    /// Clears `system_monitor` and stops its background polling loop immediately (0 Hz) (`RULE-027`).
    pub(super) fn clear_system_monitor_state(&mut self) {
        self.system_monitor = None;
        self.system_monitor_poll_task = None;
        self.system_monitor_generation = self.system_monitor_generation.wrapping_add(1);
    }

    /// Returns `true` strictly while the main window is focused and `owo-mux://system-monitor` is the active visible Center Stage view.
    pub(super) fn is_system_monitor_actively_visible(&self) -> bool {
        self.window_is_active
            && is_built_in_surface_active(
                self.runtime.controller(),
                MuxBuiltInSurface::SystemMonitor,
            )
            && self.center_webview.active_view().built_in_surface()
                == Some(MuxBuiltInSurface::SystemMonitor)
    }

    /// Keeps 1 Hz background metrics polling running strictly while `owo-mux://system-monitor` is visible and focused (0 Hz otherwise).
    pub(super) fn sync_system_monitor_poll_lifecycle(&mut self, cx: &mut Context<Self>) {
        if self.is_system_monitor_actively_visible() {
            let local_host_id = self.runtime.local_host_id().clone();
            self.ensure_system_monitor_state(local_host_id);
            if self.system_monitor_poll_task.is_none() {
                self.restart_system_monitor_poll_task(cx);
            }
            let _ = self.push_built_in_webview_snapshot_if_active(true);
        } else if self.system_monitor_poll_task.is_some() {
            self.system_monitor_poll_task = None;
            self.system_monitor_generation = self.system_monitor_generation.wrapping_add(1);
        }
    }

    /// Switches the System Monitor WebView Session to `host_id` and immediately polls that Host's live metrics.
    pub(crate) fn select_system_monitor_host(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        if self.system_monitor.is_none() {
            self.ensure_system_monitor_state(host_id);
        } else if let Some(monitor) = self.system_monitor.as_mut() {
            if !monitor.select_host(host_id.clone()) {
                return;
            }
            if monitor.selected_snapshot().is_none()
                && monitor.selected_error().is_none()
                && let Some(cached) = self.last_system_metrics_by_host.get(&host_id)
            {
                monitor.apply_snapshot(cached.clone());
            }
        }
        self.restart_system_monitor_poll_task(cx);
        let _ = self.push_built_in_webview_snapshot_if_active(true);
        cx.notify();
    }

    /// Builds a `MetricsHostTarget` for `host_id` from registered local and remote SSH Hosts.
    pub(super) fn build_metrics_host_target(&self, host_id: &HostId) -> Option<MetricsHostTarget> {
        let host = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .find(|candidate| &candidate.id == host_id)?;
        match &host.kind {
            HostKind::Local => Some(MetricsHostTarget::Local {
                host_id: host.id.clone(),
            }),
            HostKind::RemoteSsh { alias } => Some(MetricsHostTarget::RemoteSsh {
                host_id: host.id.clone(),
                ssh_alias: alias.clone(),
                remote_config: self
                    .remote_host_configs
                    .get(&host.id)
                    .cloned()
                    .map(Box::new),
            }),
        }
    }

    /// Starts (or replaces) the 1 Hz background `Utility`-QoS metrics polling loop strictly while `owo-mux://system-monitor` is visible and focused.
    pub(super) fn restart_system_monitor_poll_task(&mut self, cx: &mut Context<Self>) {
        self.system_monitor_generation = self.system_monitor_generation.wrapping_add(1);
        self.system_monitor_poll_task = None;
        if self.sim_mode {
            #[cfg(any(test, feature = "sim-harness"))]
            if let Some(monitor) = self.system_monitor.as_mut() {
                let selected_host_id = monitor.selected_host_id().clone();
                if let Some(snapshot) = self.sim_system_metrics.get(&selected_host_id).cloned() {
                    monitor.apply_snapshot(snapshot);
                } else {
                    monitor.clear_loading();
                }
            }
            return;
        }
        if !self.is_system_monitor_actively_visible() {
            return;
        }
        let Some(monitor) = self.system_monitor.as_ref() else {
            return;
        };
        let generation = self.system_monitor_generation;
        let selected_host_id = monitor.selected_host_id().clone();
        let Some(target) = self.build_metrics_host_target(&selected_host_id) else {
            if let Some(monitor) = self.system_monitor.as_mut() {
                monitor.clear_loading();
            }
            return;
        };
        let initial_prev_ticks = monitor.last_cpu_ticks(target.host_id()).or_else(|| {
            self.last_system_metrics_by_host
                .get(target.host_id())
                .and_then(|snap| snap.raw_cpu_ticks.clone())
        });
        let usage_override = self.bridges_config.usage_tsv_path.clone();
        self.system_monitor_poll_task = Some(cx.spawn(async move |this, cx| {
            let mut prev_ticks = initial_prev_ticks;
            loop {
                let target_for_poll = target.clone();
                let ticks_for_poll = prev_ticks.clone();
                let override_for_poll = usage_override.clone();
                let result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                    collect_metrics_for_host_with_override(
                        &target_for_poll,
                        ticks_for_poll.as_ref(),
                        override_for_poll.as_deref(),
                    )
                })
                .await;

                let keep_polling = this.update(cx, |shell, cx| {
                    if shell.system_monitor_generation != generation {
                        return false;
                    }
                    if !shell.is_system_monitor_actively_visible() || shell.system_monitor.is_none()
                    {
                        shell.system_monitor_poll_task = None;
                        return false;
                    }
                    let Some(monitor) = shell.system_monitor.as_mut() else {
                        shell.system_monitor_poll_task = None;
                        return false;
                    };
                    match result {
                        Ok(snapshot) => {
                            prev_ticks = snapshot.raw_cpu_ticks.clone();
                            if shell.bridges_config.usage_pill_enabled {
                                shell.status_bar_usage_by_host.insert(
                                    (snapshot.host_id.clone(), QuotaProvider::Claude),
                                    CachedHostUsage::from_collected(
                                        snapshot.agent_usage.clone(),
                                        snapshot.collected_at_epoch_secs,
                                        Instant::now(),
                                    ),
                                );
                            }
                            shell
                                .last_system_metrics_by_host
                                .insert(snapshot.host_id.clone(), snapshot.clone());
                            monitor.apply_snapshot(snapshot);
                        }
                        Err(err) => {
                            monitor.apply_error(target.host_id().clone(), err.to_string());
                        }
                    }
                    let push_failed = shell.push_built_in_webview_snapshot_if_active(true);
                    let mask = if push_failed {
                        PanelDirtyMask::STATUS_BAR.union(PanelDirtyMask::SHELL_CHROME)
                    } else {
                        PanelDirtyMask::STATUS_BAR
                    };
                    shell.notify_panels(mask, cx);
                    true
                });
                if !matches!(keep_polling, Ok(true)) {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(SYSTEM_MONITOR_POLL_INTERVAL_MS))
                    .await;
            }
        }));
    }

    /// Executes one validated [`SessionTrackerWebViewAction`] received over the `owo-mux://session-tracker` JS bridge.
    pub(super) fn handle_session_tracker_webview_action(
        &mut self,
        action: SessionTrackerWebViewAction,
        cx: &mut Context<Self>,
    ) -> bool {
        match action {
            SessionTrackerWebViewAction::AttachUnattachedPane {
                host_id,
                tmux_pane_id,
            } => {
                if let Some(existing_id) =
                    self.find_live_session_for_tmux_pane(&host_id, &tmux_pane_id)
                {
                    self.focus_session_from_built_in_webview(existing_id, cx);
                    return true;
                }
                let live_sessions = self.live_sessions_by_tmux_pane();
                let unattached = self.unattached_live_panes_excluding(&live_sessions);
                if let Some(pane) = unattached
                    .into_iter()
                    .find(|p| p.host_id == host_id && p.tmux_pane_id == tmux_pane_id)
                {
                    self.attach_unattached_pane(pane, None, None, cx);
                    true
                } else {
                    self.set_last_error("cockpit.webviews", format!(
                        "Unattached pane `{tmux_pane_id}` on `{host_id}` is no longer available"
                    ));
                    let _ = self.push_built_in_webview_snapshot_if_active(true);
                    true
                }
            }
            SessionTrackerWebViewAction::ReopenHistory {
                host_id,
                title,
                closed_at_ms,
            } => {
                if let Some(entry) = self
                    .session_history
                    .entries()
                    .iter()
                    .find(|e| {
                        e.host_id == host_id && e.title == title && e.closed_at_ms == closed_at_ms
                    })
                    .cloned()
                {
                    self.reopen_session_from_history(entry, None, cx);
                    true
                } else {
                    self.set_last_error("cockpit.webviews", format!(
                        "Session history entry `{title}` is no longer available"
                    ));
                    let _ = self.push_built_in_webview_snapshot_if_active(true);
                    true
                }
            }
            SessionTrackerWebViewAction::DeleteHistory {
                host_id,
                title,
                closed_at_ms,
            } => {
                if let Some(entry) = self
                    .session_history
                    .entries()
                    .iter()
                    .find(|e| {
                        e.host_id == host_id && e.title == title && e.closed_at_ms == closed_at_ms
                    })
                    .cloned()
                {
                    self.delete_session_history_entry(entry, cx);
                    true
                } else {
                    let _ = self.push_built_in_webview_snapshot_if_active(true);
                    true
                }
            }
            SessionTrackerWebViewAction::ClearHistory => {
                self.clear_session_history(cx);
                true
            }
            SessionTrackerWebViewAction::ClearAllSessions => {
                self.clear_all_sessions(cx);
                true
            }
            SessionTrackerWebViewAction::LaunchWorkspacePreset { slug } => {
                self.launch_workspace_preset_with_toast(&slug, cx);
                true
            }
            SessionTrackerWebViewAction::SaveWorkspacePreset { slug, label } => {
                self.save_workspace_preset_with_toast(&slug, label.as_deref(), cx);
                true
            }
            SessionTrackerWebViewAction::DeleteWorkspacePreset { slug } => {
                self.delete_workspace_preset_with_toast(&slug, cx);
                true
            }
        }
    }

    /// Opens or focuses the `owo-ui://room/` WebView Session in Center Stage.
    pub(super) fn open_room_webview_session(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<(SessionId, bool), CoreError> {
        let target = OwOUiWebViewTarget::new(OwOUiSurface::Room, None)?;
        self.open_ui_webview_session(target, window, cx)
    }

    /// Confirms the pending Join Room sheet using canonical `owod.sock` / `room/control.sock` paths.
    pub(crate) fn confirm_pending_room_join(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let owod_sock = owo_ctl::resolve_socket_path().ok();
        let room_sock = owo_mux_core::default_owo_room_socket_path();
        let _ = self.confirm_pending_room_join_with_sockets(
            owod_sock.as_deref(),
            room_sock.as_deref(),
            window,
            cx,
        );
    }

    /// Confirms the pending Join Room sheet against explicit `owod.sock` and `room/control.sock` paths.
    ///
    /// On success, clears and zeroizes `k` and opens `OwOUiSurface::Room`.
    /// When `owo-roomd` is offline or not installed, keeps the sheet open with an inline error
    /// and optional safe HTTPS browser fallback (`https://<host>/room/<id>`, never containing `k`).
    pub(crate) fn confirm_pending_room_join_with_sockets(
        &mut self,
        owod_sock: Option<&Path>,
        room_sock: Option<&Path>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<(), RoomJoinIpcError> {
        let Some(link) = self
            .pending_room_join
            .as_ref()
            .map(|pending| pending.link.clone())
        else {
            return Ok(());
        };
        let result = forward_room_join_ipc(&link, owod_sock, room_sock);
        match result {
            Ok(()) => {
                if let Some(mut pending) = self.pending_room_join.take() {
                    pending.clear_and_zeroize();
                }
                self.sync_modal_webview_occlusion();
                if let Err(err) = self.open_room_webview_session(window, cx) {
                    self.set_last_error("cockpit.webviews", err.to_string());
                }
                cx.notify();
                Ok(())
            }
            Err(err) => {
                if let Some(pending) = self.pending_room_join.as_mut() {
                    let message = err.message().to_string();
                    match &err {
                        RoomJoinIpcError::Offline(_) => {
                            pending.set_offline_fallback(message);
                        }
                        RoomJoinIpcError::SecurityRejected(_) | RoomJoinIpcError::Failed(_) => {
                            pending.set_error(message);
                        }
                    }
                }
                cx.notify();
                Err(err)
            }
        }
    }
}

/// Per-attempt timeout used when forwarding a confirmed `room.join` request over local `AF_UNIX`.
const ROOM_JOIN_IPC_TIMEOUT: Duration = Duration::from_secs(2);

/// Returns `true` when `err` represents a fail-closed socket permission, symlink, or peer-auth violation.
fn is_room_join_security_error(err: &owo_ctl::CtlError) -> bool {
    matches!(
        err,
        owo_ctl::CtlError::SymlinkRefused(_)
            | owo_ctl::CtlError::InsecurePermissions { .. }
            | owo_ctl::CtlError::PeerAuth(_)
            | owo_ctl::CtlError::PeerUidMismatch { .. }
            | owo_ctl::CtlError::PtyAncestryDenied(_)
            | owo_ctl::CtlError::InvalidPath { .. }
    )
}

/// Returns `true` when `err` indicates the target daemon socket is absent, not running, or missing `room`.
fn is_room_join_offline_error(err: &owo_ctl::CtlError) -> bool {
    match err {
        owo_ctl::CtlError::Io { source, .. } => matches!(
            source.kind(),
            std::io::ErrorKind::NotFound
                | std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::TimedOut
        ),
        owo_ctl::CtlError::Timeout(_) => true,
        owo_ctl::CtlError::Remote(obj) => matches!(
            obj.code,
            owo_ctl::ErrorCode::Unavailable | owo_ctl::ErrorCode::MethodNotFound
        ),
        _ => false,
    }
}

/// Connects to a verified `0600` `AF_UNIX` socket (`getpeereid()` checked), completes `hello`,
/// and invokes `command.invoke` (`room.join`) without ever echoing raw `k` in errors.
fn invoke_room_join_on_socket(
    socket_path: &Path,
    link: &owo_mux_core::OwoRoomJoinLink,
) -> Result<(), Box<owo_ctl::CtlError>> {
    let mut client =
        owo_ctl::CtlClient::connect(socket_path, ROOM_JOIN_IPC_TIMEOUT).map_err(Box::new)?;
    let hello = owo_ctl::HelloParams {
        protocol: owo_ctl::PROTOCOL_NAME.to_string(),
        protocol_version: owo_ctl::PROTOCOL_VERSION,
        min_protocol_version: owo_ctl::MIN_PROTOCOL_VERSION,
        spec_version: None,
        max_frame_bytes: owo_ctl::MAX_FRAME_BYTES as u32,
        role: owo_ctl::PeerRole::Client,
        client: owo_ctl::ClientIdentity {
            service_id: Some("mux".to_string()),
            version: env!("CARGO_PKG_VERSION").to_string(),
            pid: std::process::id(),
            instance_id: format!("mux-room-join-{}", std::process::id()),
        },
        capabilities: Vec::new(),
    };
    client.handshake(&hello).map_err(Box::new)?;

    let mut arguments = serde_json::Map::new();
    arguments.insert("host".into(), serde_json::Value::String(link.host.clone()));
    arguments.insert("id".into(), serde_json::Value::String(link.room_id.clone()));
    arguments.insert(
        "k".into(),
        serde_json::Value::String(link.key.expose().to_string()),
    );
    let invoke = owo_ctl::CommandInvokeParams {
        command: "room.join".to_string(),
        arguments,
        timeout_ms: Some(5_000),
        approval_token: None,
    };
    invoke.validate().map_err(Box::new)?;
    let params_val = serde_json::to_value(&invoke)
        .map_err(|err| Box::new(owo_ctl::CtlError::InvalidFrame(format!("serialize command.invoke: {err}"))))?;
    let serde_json::Value::Object(params) = params_val else {
        return Err(Box::new(owo_ctl::CtlError::InvalidFrame(
            "command.invoke params did not serialize to object".into(),
        )));
    };
    let _ = client.call("command.invoke", params).map_err(Box::new)?;
    Ok(())
}

/// Forwards a confirmed `owo://room/join` request to `owod.sock` (`command.invoke` on `room`) or
/// falls back to `~/Library/Application Support/owo/room/control.sock` (`0600` + `getpeereid()`).
pub(crate) fn forward_room_join_ipc(
    link: &owo_mux_core::OwoRoomJoinLink,
    owod_sock: Option<&Path>,
    room_sock: Option<&Path>,
) -> Result<(), RoomJoinIpcError> {
    if let Some(path) = owod_sock {
        match invoke_room_join_on_socket(path, link) {
            Ok(()) => return Ok(()),
            Err(err) if is_room_join_security_error(&err) => {
                return Err(RoomJoinIpcError::SecurityRejected(
                    "Refused to connect to owod.sock: socket failed permission or peer identity check.".into(),
                ));
            }
            Err(err) if is_room_join_offline_error(&err) => {}
            Err(_) => {
                return Err(RoomJoinIpcError::Failed(
                    "OwO daemon rejected the room join request.".into(),
                ));
            }
        }
    }

    if let Some(path) = room_sock {
        match invoke_room_join_on_socket(path, link) {
            Ok(()) => return Ok(()),
            Err(err) if is_room_join_security_error(&err) => {
                return Err(RoomJoinIpcError::SecurityRejected(
                    "Refused to connect to owo-roomd: control.sock failed 0600 or peer identity check.".into(),
                ));
            }
            Err(err) if is_room_join_offline_error(&err) => {}
            Err(_) => {
                return Err(RoomJoinIpcError::Failed(
                    "owo-roomd rejected the room join request.".into(),
                ));
            }
        }
    }

    Err(RoomJoinIpcError::Offline(
        "OwO Room daemon (owo-roomd) is not installed or running. Start OwO Room or open the room in your browser.".into(),
    ))
}
