use super::*;

/// Observed bottom Artifact hover preview lifecycle state exposed to headless `sim-harness` visual tests (`#252`).
#[cfg(any(test, feature = "sim-harness"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimArtifactPreviewState {
    /// No bottom hover preview is currently active.
    Idle,
    /// Remote SSH fetch or offscreen `1440×900` `WKWebView` snapshot is currently in flight.
    Loading,
    /// Captured `1440×900` desktop screenshot `RenderImage` is ready and painted in GPUI.
    Ready,
    /// Preview resolution, SSH pull, or offscreen snapshot failed with a diagnostic message.
    Error(String),
    /// claude.ai link card shown without any webview load (`#383`).
    LinkCard,
}

/// Pre-validated simulated shell state produced prior to infallible GPUI entity creation (`RULE-025`).
#[cfg(any(test, feature = "sim-harness"))]
pub(super) struct PreparedSimulatedShell {
    pub(super) runtime: CockpitRuntime<AppSessionBackend, AppTerminalBackend>,
    pub(super) buddies: BuddiesSliverState,
    pub(super) app_settings: AppSettings,
    pub(super) theme_preset: ThemePreset,
    pub(super) theme_colors: ThemeColors,
    pub(super) tickets: TicketsPanelState,
    pub(super) tickets_was_visible: bool,
    pub(super) artifacts_was_visible: bool,
    pub(super) keep_alive: KeepAliveController<AppPowerAssertion>,
    pub(super) keep_alive_enabled_since: Option<Instant>,
    pub(super) status_bar_usage_by_host: BTreeMap<(HostId, QuotaProvider), CachedHostUsage>,
    pub(super) artifact_panel: ArtifactPanelHost,
    pub(super) artifact_preview_host: ArtifactPanelHost,
    pub(super) ambient_sliver: AmbientSliverHost,
    pub(super) sidebar_mode: SidebarMode,
    pub(super) last_sessions_cwd_hash: u64,
    pub(super) next_session_label_number: u64,
    pub(super) session_history: SessionHistory,
    pub(super) sim_system_metrics: BTreeMap<HostId, owo_mux_core::SystemMetricsSnapshot>,
    pub(super) sim_epoch_ms: u64,
    pub(super) artifact_temp_dir: Option<Arc<SimTempArtifactDir>>,
}

impl CockpitShell {
    /// Initializes a deterministic, zero-side-effect simulated `CockpitShell` from `fixture` (`PROG-045`).
    ///
    /// Disables all `$HOME` persistence paths, uses `AssetRegistry::in_memory()`, skips live PTY,
    /// SSH, GitHub, IOKit, AppKit bell, and background poller side effects (`sim_mode = true`),
    /// locks the Ambient bar at `fixture.ambient_phase_ms`, and seeds all UI panels from `fixture`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn new_simulated(
        fixture: SimFixture,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Self, CoreError> {
        let prepared = Self::prepare_simulated_parts(fixture)?;
        Ok(Self::from_prepared_simulated_parts(prepared, window, cx))
    }

    /// Fallibly prepares all simulated runtime/settings state and mounts `Entity<CockpitShell>` infallibly inside `cx.new` (`RULE-025`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn new_simulated_entity(
        fixture: SimFixture,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, CoreError> {
        let prepared = Self::prepare_simulated_parts(fixture)?;
        Ok(cx.new(|cx| Self::from_prepared_simulated_parts(prepared, window, cx)))
    }

    /// Executes every fallible simulated setup step prior to GPUI entity construction (`RULE-025`, `RULE-027`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub(super) fn prepare_simulated_parts(
        fixture: SimFixture,
    ) -> Result<PreparedSimulatedShell, CoreError> {
        let initial_size = TerminalSize::new_clamped(
            INITIAL_TERMINAL_COLS,
            INITIAL_TERMINAL_ROWS,
            INITIAL_CELL_WIDTH_PX,
            INITIAL_CELL_HEIGHT_PX,
        );

        let BuiltSimRuntime {
            mut runtime,
            session_ids,
        } = fixture.build_runtime(initial_size)?;

        match fixture.right_drawer_tab {
            Some(tab) => {
                runtime.select_right_drawer_tab(tab)?;
            }
            None => {
                let _ = runtime.set_panel_visible(PanelSlot::Tickets, false);
                let _ = runtime.set_panel_visible(PanelSlot::Artifact, false);
            }
        }

        let mut buddies = BuddiesSliverState::new();
        let mut app_settings = fixture.app_settings.clone();
        app_settings.theme_preset = fixture.theme_preset;
        app_settings.keep_alive_enabled = fixture.keep_alive_enabled;
        sync_app_settings_terminal_font_size(&mut app_settings);
        let (theme_preset, theme_colors) =
            apply_startup_app_settings(&mut runtime, &mut buddies.controller, &app_settings)?;

        let mut tickets_config = TicketsConfig::default();
        tickets_config
            .watched_repos
            .push(fixture.tickets_repo.clone());
        let mut tickets = TicketsPanelState::new(tickets_config, None);
        tickets.current_repo = Some(fixture.tickets_repo.clone());
        tickets
            .discovered_repos
            .insert(fixture.tickets_repo.clone());
        tickets.records = fixture.tickets.clone();
        tickets.record_repo_synced(&fixture.tickets_repo, fixture.now_ms);
        tickets.rebuild_grouped(runtime.controller());

        let mut keep_alive =
            KeepAliveController::new(AppPowerAssertion::sim(fixture.power_environment));
        if fixture.keep_alive_enabled {
            let _ = keep_alive.enable()?;
            let _ = keep_alive.apply_probed_environment(fixture.power_environment);
        }
        let keep_alive_enabled_since = keep_alive.is_enabled().then(Instant::now);

        let now_instant = Instant::now();
        let status_bar_usage_by_host: BTreeMap<(HostId, QuotaProvider), CachedHostUsage> = fixture
            .system_metrics
            .iter()
            .map(|(host_id, snapshot)| {
                (
                    (host_id.clone(), QuotaProvider::Claude),
                    CachedHostUsage::from_collected(
                        snapshot.agent_usage.clone(),
                        snapshot.collected_at_epoch_secs,
                        now_instant,
                    ),
                )
            })
            .collect();

        let mut artifact_panel = ArtifactPanelHost::new();
        artifact_panel.set_visible(runtime.controller().is_panel_visible(PanelSlot::Artifact));
        let mut artifact_preview_host = ArtifactPanelHost::new();
        artifact_preview_host.set_visible(false);
        let tickets_was_visible = runtime.controller().is_panel_visible(PanelSlot::Tickets);
        let artifacts_was_visible = runtime.controller().is_panel_visible(PanelSlot::Artifact);

        let mut ambient_sliver = AmbientSliverHost::new(
            AmbientSliverState::new(fixture.ambient_visible, fixture.ambient_preset),
            true,
        );
        ambient_sliver.set_fixed_phase_ms(fixture.ambient_phase_ms);

        let last_sessions_cwd_hash = compute_sessions_cwd_hash(runtime.controller(), |id| {
            runtime.session_backend().session_tmux_pane_id(id).is_some()
        });
        let next_session_label_number = (session_ids.len() as u64).saturating_add(1);
        let session_history = SessionHistory::from_entries(fixture.session_history.clone());
        let artifact_temp_dir = fixture.artifact_temp_dir();

        Ok(PreparedSimulatedShell {
            runtime,
            buddies,
            app_settings,
            theme_preset,
            theme_colors,
            tickets,
            tickets_was_visible,
            artifacts_was_visible,
            keep_alive,
            keep_alive_enabled_since,
            status_bar_usage_by_host,
            artifact_panel,
            artifact_preview_host,
            ambient_sliver,
            sidebar_mode: fixture.sidebar_mode,
            last_sessions_cwd_hash,
            next_session_label_number,
            session_history,
            sim_system_metrics: fixture.system_metrics,
            sim_epoch_ms: u64::try_from(fixture.epoch_secs)
                .unwrap_or(0)
                .saturating_mul(1_000),
            artifact_temp_dir,
        })
    }

    /// Infallibly attaches GPUI focus handles, child panel entities, and subscriptions to `PreparedSimulatedShell`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub(super) fn from_prepared_simulated_parts(
        prepared: PreparedSimulatedShell,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let PreparedSimulatedShell {
            runtime,
            buddies,
            app_settings,
            theme_preset,
            theme_colors,
            tickets,
            tickets_was_visible,
            artifacts_was_visible,
            keep_alive,
            keep_alive_enabled_since,
            status_bar_usage_by_host,
            artifact_panel,
            artifact_preview_host,
            ambient_sliver,
            sidebar_mode,
            last_sessions_cwd_hash,
            next_session_label_number,
            session_history,
            sim_system_metrics,
            sim_epoch_ms,
            artifact_temp_dir,
        } = prepared;
        let sim_user_terminal_overrides = app_settings.terminal.diff_from_defaults();
        let main_window_id = macos_window::cg_window_id_from_window(window);

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);
        let window_handle = window.window_handle();
        let ui_heartbeat = Arc::new(UiHeartbeat::new_now());
        let (pty_wakeup_signal, _pty_wakeup_rx) = wakeup_channel();
        let (power_env_wakeup_signal, _power_env_wakeup_rx) = wakeup_channel();

        let activation_subscription = cx.observe_window_activation(window, |shell, window, cx| {
            let is_active = window.is_window_active();
            shell.window_is_active = is_active;
            if !is_active {
                shell.sidebar_drag = None;
                shell.close_button_hold = None;
            }
            cx.notify();
        });

        let weak_shell = cx.entity().downgrade();
        let sidebar_view = cx.new(|_| SidebarPanelView {
            shell: weak_shell.clone(),
        });
        let terminal_view = cx.new(|_| TerminalPanelView {
            shell: weak_shell.clone(),
        });
        let center_terminal_pane = cx
            .new(|cx| TerminalPane::new(TerminalPaneRole::Center, weak_shell.clone(), window, cx));
        let helper_terminal_pane = cx
            .new(|cx| TerminalPane::new(TerminalPaneRole::Helper, weak_shell.clone(), window, cx));
        let ambient_view = cx.new(|_| AmbientPanelView {
            shell: weak_shell.clone(),
        });
        let right_drawer_view = cx.new(|_| RightDrawerPanelView {
            shell: weak_shell.clone(),
        });
        let status_bar_view = cx.new(|_| StatusBarPanelView { shell: weak_shell });
        let self_notify_subscription = cx.observe_self(|shell, cx| {
            if shell.pending_scoped_shell_notify {
                shell.pending_scoped_shell_notify = false;
                return;
            }
            shell.notify_all_cached_panels(cx);
        });
        let window_bounds_subscription = cx.observe_window_bounds(window, |shell, window, cx| {
            shell.sync_stage_rect_from_window(window);
            shell.notify_panels(
                PanelDirtyMask::TERMINAL.union(PanelDirtyMask::RIGHT_DRAWER),
                cx,
            );
        });
        if runtime.controller().active_session_id().is_some() {
            center_terminal_pane.read(cx).focus_handle().focus(window);
        }

        let sim_stage_rect_hub = Arc::new(macos_window::StageRectHub::new(std::process::id()));
        sim_stage_rect_hub.update_sessions(
            runtime.controller().active_session_id(),
            runtime
                .controller()
                .sessions()
                .iter()
                .map(|session| (session.id, session.external_app.clone())),
        );

        Self {
            runtime,
            buddies,
            window_is_active: true,
            keep_alive,
            keep_alive_enabled_since,
            keep_alive_error: None,
            power_env_observer: None,
            power_env_wakeup_signal,
            _power_env_wakeup_task: Task::ready(()),
            power_probe_fallback_next_ms: None,
            power_probe_in_flight: false,
            power_probe_requeue: false,
            lid_sleep: LidSleepWiring::default(),
            status_line_offer: StatusLineOffer::default(),
            sidebar_view,
            terminal_view,
            center_terminal_pane,
            helper_terminal_pane,
            ambient_view,
            right_drawer_view,
            status_bar_view,
            pending_scoped_shell_notify: false,
            _self_notify_subscription: self_notify_subscription,
            focus_handle,
            cached_cell_width: None,
            sidebar_breathing_next_ms: None,
            status_bar_breathing_next_ms: None,
            mouse_hidden_while_typing: false,
            webview_cursor_preserved: false,
            sidebar_rename: None,
            sidebar_mode,
            sidebar_context_menu: None,
            buddy_picker: None,
            easter_egg_clicks: EasterEggClickTracker::new(),
            sidebar_drag: None,
            sidebar_item_spans: Rc::new(RefCell::new(Vec::new())),
            sessions_state_path: None,
            session_history_path: None,
            session_history,
            session_history_persist_enabled: false,
            pending_remote_sessions: Vec::new(),
            live_saved_session_slots: HashMap::new(),
            user_reordered_sessions: false,
            pruned_remote_hosts: HashSet::new(),
            dismissed_remote_panes: BTreeMap::new(),
            saved_remote_roster_hosts: HashSet::new(),
            unadopted_remote_panes: Vec::new(),
            startup_fallback_shell_pending: false,
            user_switched_session: false,
            persisted_on_shutdown: true,
            persistence_worker: PersistenceWorker::new(),
            clipboard_writer: ClipboardWriter::new(),
            terminal_bridge: None,
            last_sessions_cwd_hash,
            sessions_cwd_dirty_since_ms: None,
            next_session_label_number,
            artifact_panel,
            center_webview: CenterStageWebViewHost::new(theme_colors, true),
            owo_cli_installed: false,
            configured_apps: Vec::new(),
            artifact_preview_host,
            artifact_snapshotter: OffscreenArtifactSnapshotter::new(),
            artifact_snapshot_cache: ArtifactSnapshotCache::default(),
            artifact_hover_preview: ArtifactHoverPreviewState::new(),
            artifact_section_collapse: SessionSectionCollapseState::default(),
            artifact_preview_timer_task: None,
            artifact_preview_snapshot_task: None,
            ambient_sliver,
            ambient_state_path: None,
            settings_path: None,
            host_config_path: None,
            app_settings,
            assets: AssetRegistry::in_memory(),
            custom_palette_id: None,
            custom_buddy_characters: BTreeMap::new(),
            local_buddy_packs: Vec::new(),
            pack_reload_generation: 0,
            remote_artifact_cache: None,
            cached_remote_artifacts: HashMap::new(),
            remote_artifact_fetch: RemoteArtifactFetchTracker::new(),
            in_flight_artifact_shares: HashSet::new(),
            right_drawer_resize: RightPanelResizeState::new(),
            last_error: None,
            last_toasted_error: None,
            toasts: ToastCenter::new(),
            bell_player: AppBellPlayer::sim(),
            tickets,
            tickets_was_visible,
            artifacts_was_visible,
            artifact_probe_task: None,
            artifact_probe_generation: 0,
            in_flight_artifact_probe_session: None,
            artifacts_refreshing: false,
            artifacts_refresh_pulse_task: None,
            remote_host_configs: HashMap::new(),
            last_active_session_cwd: None,
            theme_preset,
            theme_colors,
            registered_wasm_panels: BTreeMap::new(),
            active_wasm_panel_id: None,
            active_context_override: None,
            shared_defaults: OwoSharedDefaultsConfig::default(),
            in_flight_dispatches: HashSet::new(),
            in_flight_coordinated_dispatches: HashSet::new(),
            in_flight_audit_nudges: HashSet::new(),
            daily_audit_by_key: HashMap::new(),
            daily_audit_in_flight: HashSet::new(),
            daily_audit_reprobe_task: None,
            next_file_drop_sequence: INITIAL_FILE_DROP_SEQUENCE,
            in_flight_remote_drops: BTreeMap::new(),
            native_drag_hover_target: None,
            terminal_drop_bridge: Arc::new(macos_window::TerminalDropBridge::new(
                wakeup_channel().0,
            )),
            _terminal_drop_observer: None,
            pending_terminal_focus: false,
            pending_helper_focus: false,
            window_handle,
            main_window_id,
            ui_heartbeat,
            control_rx: None,
            _control_listener: None,
            echo_suppressor: Arc::new(Mutex::new(EchoSuppressor::new())),
            config_reload_rx: None,
            ecosystem_state_rx: None,
            ecosystem_badges: Vec::new(),
            last_owod_live_state: None,
            _config_watcher: None,
            ghostty_config: ambient_theme::GhosttyConfigOverlayState {
                user_overrides: sim_user_terminal_overrides,
                ..ambient_theme::GhosttyConfigOverlayState::default()
            },
            helper_session_ids: Arc::new(Mutex::new(HashSet::new())),
            stage_rect_hub: sim_stage_rect_hub,
            _stage_workspace_observer: None,
            _window_bounds_subscription: Some(window_bounds_subscription),
            borderless_fullscreen: None,
            started_at: Instant::now(),
            _activation_subscription: activation_subscription,
            pty_wakeup_signal,
            frame_drain_generation: 0,
            active_frame_drain: None,
            pty_drain_pending_for_frame: false,
            scheduled_deadline_ms: None,
            adopted_pid_check_next_ms: None,
            _pty_wakeup_task: Task::ready(()),
            _control_wakeup_task: Task::ready(()),
            deadline_timer_task: None,
            hot_reload_task: None,
            command_palette: None,
            pending_room_join: None,
            selected_kanban_ticket_id: None,
            close_button_hold: None,
            close_button_hold_generation: 0,
            last_close_button_short_click: None,
            paste_confirm_pending: false,
            system_monitor: None,
            system_monitor_poll_task: None,
            system_monitor_generation: 0,
            status_bar_usage_by_host,
            last_system_metrics_by_host: sim_system_metrics.clone(),
            status_bar_agent_context_by_session: HashMap::new(),
            status_bar_agent_context_polled_at: HashMap::new(),
            claude_hook_seen_by_session: HashMap::new(),
            last_claude_hook_poll_ms: 0,
            status_bar_usage_poll_task: None,
            status_bar_usage_poll_host_id: None,
            status_bar_usage_poll_provider: None,
            status_bar_usage_poll_session_id: None,
            status_bar_usage_poll_generation: 0,
            manual_refresh_task: None,
            manual_refresh_generation: 0,
            sim_mode: true,
            sim_system_metrics,
            sim_epoch_ms,
            _sim_artifact_temp_dir: artifact_temp_dir,
            sim_activated_external_app_sessions: Vec::new(),
            sim_sidebar_render_count: 0,
            bridges_config: BridgesConfig::default(),
            speak_installed: false,
            addons_state: AddonLifecycleState::default(),
            addon_lifecycle_tasks: [None, None, None, None],
            transcripts_panel: TranscriptsPanelState::default(),
            speak_fetch_task: None,
            speak_fetch_in_flight: false,
            speak_last_fingerprint: None,
            speak_last_fingerprint_check_ms: None,
            speak_last_full_poll_ms: None,
            speak_last_install_probe_ms: None,
            speak_last_launch_ms: None,
            speak_launch_repoll_task: None,
            debug_hud_open: false,
            debug_frame_timings: FrameTimingRingBuffer::new(),
            debug_pty_tracker: PtyThroughputTracker::new(),
            debug_hud_next_refresh_ms: None,
            debug_benchmark_report: None,
            debug_benchmark_running: false,
            debug_benchmark_task: None,
            debug_benchmark_generation: 0,
            debug_sim_remote_latency_ms: None,
        }
    }

    /// Returns `true` when this shell was booted in build-time `sim-harness` simulation mode.
    #[cfg(any(test, feature = "sim-harness"))]
    pub const fn sim_is_simulated(&self) -> bool {
        self.sim_mode
    }

    /// Attaches the native AppKit `TerminalDropObserver` onto `window`'s `GPUIView` in `sim_mode`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_attach_terminal_drop_observer(&mut self, window: &Window) -> bool {
        self._terminal_drop_observer = macos_window::TerminalDropObserver::attach(
            window,
            Arc::clone(&self.terminal_drop_bridge),
        );
        self._terminal_drop_observer.is_some()
    }

    /// Drains queued AppKit drag-hover and drop events into `CockpitShell` in `sim_mode`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_drain_native_file_drops(&mut self, cx: &mut Context<Self>) {
        self.drain_native_file_drops(cx);
    }

    /// Returns the shell's current native drag-hover target in `sim_mode`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub const fn sim_native_drag_hover_target(&self) -> Option<macos_window::TerminalDropTarget> {
        self.native_drag_hover_target
    }

    /// Returns a handle to the shell's `TerminalDropBridge` in `sim_mode`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_terminal_drop_bridge(&self) -> Arc<macos_window::TerminalDropBridge> {
        Arc::clone(&self.terminal_drop_bridge)
    }

    /// Returns bytes written to `session_id`'s simulated PTY input buffer in `sim_mode`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_written_input(&mut self, session_id: SessionId) -> Vec<u8> {
        self.runtime
            .session_backend_mut()
            .as_sim_mut()
            .and_then(|sim| sim.written_input(session_id))
            .map(<[u8]>::to_vec)
            .unwrap_or_default()
    }

    /// Registers a simulated non-headless External App Session in `sim_mode` and repaints the Sidebar.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_register_external_app_session(
        &mut self,
        title: String,
        bundle_id: String,
        cx: &mut Context<Self>,
    ) -> Result<SessionId, CoreError> {
        let target = ExternalAppTarget {
            bundle_id: Some(bundle_id),
            app_name: Some(title.clone()),
            pid: None,
            subtitle: None,
            window_key: None,
            surface: None,
        };
        let id = self
            .runtime
            .register_external_app_session(title, target, None)?;
        self.notify_panels(
            PanelDirtyMask::SIDEBAR.union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
        Ok(id)
    }

    /// Returns the painted `(top_y_px, bottom_y_px)` spans of every Sidebar display item from the last frame.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_sidebar_item_spans(&self) -> Vec<(f32, f32)> {
        self.sidebar_item_spans
            .borrow()
            .iter()
            .map(|span| (span.top_y_px, span.bottom_y_px))
            .collect()
    }

    /// Drains the list of External App Session IDs for which `activate_external_app_for_session` fired in `sim_mode`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_take_activated_external_app_sessions(&mut self) -> Vec<SessionId> {
        std::mem::take(&mut self.sim_activated_external_app_sessions)
    }

    /// Forces `pending_scoped_shell_notify` for headless GPUI tests covering the cached-panel repaint race.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_set_pending_scoped_shell_notify(&mut self, pending: bool) {
        self.pending_scoped_shell_notify = pending;
    }

    /// Returns the total number of `SidebarPanelView::render` frames painted so far.
    #[cfg(any(test, feature = "sim-harness"))]
    pub const fn sim_sidebar_render_count(&self) -> usize {
        self.sim_sidebar_render_count
    }

    /// Returns `(armed, active_dragging)` for the current Sidebar drag interaction.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_sidebar_drag_state(&self) -> (bool, bool) {
        self.sidebar_drag
            .as_ref()
            .map_or((false, false), |drag| (true, drag.is_dragging))
    }

    /// Drives `handle_sidebar_session_mouse_down` directly in `sim-harness` headless GPUI tests.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_sidebar_session_mouse_down(
        &mut self,
        session_id: SessionId,
        source_index: usize,
        press_y_px: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_sidebar_session_mouse_down(session_id, source_index, press_y_px, window, cx);
    }

    /// Drives `handle_sidebar_drag_mouse_move` directly in `sim-harness` headless GPUI tests.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_sidebar_drag_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        self.handle_sidebar_drag_mouse_move(event, cx)
    }

    /// Drives `handle_sidebar_drag_mouse_up` directly in `sim-harness` headless GPUI tests.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_sidebar_drag_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.handle_sidebar_drag_mouse_up(event, window, cx)
    }

    /// Creates a collapsed or expanded folder containing `session_id` in `sim-harness` headless tests.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_create_folder_with_session(
        &mut self,
        name: &str,
        session_id: SessionId,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> Result<String, CoreError> {
        let folder = self.runtime.create_folder(name)?;
        self.runtime
            .set_session_folder(session_id, Some(&folder.id))?;
        if collapsed {
            self.runtime.toggle_folder_collapsed(&folder.id)?;
        }
        self.notify_panels(
            PanelDirtyMask::SIDEBAR.union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
        Ok(folder.id)
    }

    /// Returns whether `folder_id` is currently collapsed in `sim-harness` headless tests.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_is_folder_collapsed(&self, folder_id: &str) -> Option<bool> {
        self.runtime
            .controller()
            .folder(folder_id)
            .map(|folder| folder.collapsed)
    }

    /// Returns the active collapsed-folder auto-expand timer generation while dragging over a collapsed folder.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_sidebar_auto_expand_generation(&self) -> Option<u64> {
        self.sidebar_drag
            .as_ref()
            .and_then(|drag| drag.hovered_collapsed_folder.as_ref())
            .map(|(_, _, generation)| *generation)
    }

    /// Evaluates collapsed-folder drag auto-expand at `elapsed` past hover start in `sim-harness` headless tests.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_try_auto_expand_hovered_folder(
        &mut self,
        generation: u64,
        elapsed: Duration,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(started_at) = self
            .sidebar_drag
            .as_ref()
            .and_then(|drag| drag.hovered_collapsed_folder.as_ref())
            .map(|(_, started_at, _)| *started_at)
        else {
            return false;
        };
        self.try_auto_expand_hovered_folder(generation, started_at + elapsed, cx)
    }

    /// Starts a Sidebar Session `×` hold-to-close gesture in `sim-harness` headless tests.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_begin_session_close_hold(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        self.app_settings.confirm_close_session = true;
        let target = CloseHoldTarget::Session(session_id);
        if !self.close_hold_target_exists(&target) {
            return;
        }
        self.close_button_hold_generation = self.close_button_hold_generation.wrapping_add(1);
        self.close_button_hold = Some(CloseButtonHoldState::new(
            target,
            Instant::now(),
            self.close_button_hold_generation,
        ));
        self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
    }

    /// Releases a Sidebar Session `×` hold-to-close gesture at `elapsed` past press start in `sim-harness` headless tests.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_release_session_close_hold_at(
        &mut self,
        session_id: SessionId,
        elapsed: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(started_at) = self.close_button_hold.as_ref().map(|hold| hold.started_at) else {
            return false;
        };
        let target = CloseHoldTarget::Session(session_id);
        match release_close_button_hold(&mut self.close_button_hold, &target, started_at + elapsed)
        {
            CloseButtonHoldRelease::Ignored => false,
            CloseButtonHoldRelease::ShortClick(_) => {
                self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
                true
            }
            CloseButtonHoldRelease::Completed(completed_target) => {
                self.complete_close_hold_target(completed_target, window, cx);
                true
            }
        }
    }

    /// Returns whether a Sidebar `×` hold-to-close gesture is currently active.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_has_active_close_hold(&self) -> bool {
        self.close_button_hold.is_some()
    }

    /// Snapshots and round-trips persisted session ordering through `owo_mux_core::session_persistence` JSON.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_roundtrip_persisted_session_titles(&self) -> Result<Vec<String>, String> {
        let backend = self.runtime.session_backend();
        let state = capture_persisted_sessions_preserving_order(
            self.runtime.controller(),
            &self.buddies.controller,
            &self.pending_remote_sessions,
            &self.live_saved_session_slots,
            |session_id| backend.session_tmux_pane_id(session_id),
        )
        .with_sidebar_mode(self.sidebar_mode);
        let payload = serialize_sessions_state(&state);
        let loaded =
            owo_mux_core::parse_sessions_state(&payload).map_err(|err| err.to_string())?;
        Ok(loaded.sessions.into_iter().map(|s| s.title).collect())
    }

    /// Drives any synchronous `UiNavigationTarget` directly in-process and returns the resulting `UiStateSnapshot`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_navigate_ui(
        &mut self,
        target: UiNavigationTarget,
        cx: &mut Context<Self>,
    ) -> Result<UiStateSnapshot, ControlError> {
        let (result, _) = self.execute_sync_navigate_ui(target, cx);
        result?;
        Ok(self.ui_state_snapshot(cx))
    }

    /// Returns the live `UiStateSnapshot` for in-process visual test assertions.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_ui_state(&self, cx: &App) -> UiStateSnapshot {
        self.ui_state_snapshot(cx)
    }

    /// Switches the active `ThemePreset` in-process without disk persistence.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_set_theme(&mut self, preset: ThemePreset, cx: &mut Context<Self>) {
        self.set_theme_preset(preset, cx);
    }

    /// Toggles visibility of a built-in `PanelSlot` in-process for visual state matrix capture.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_toggle_panel(
        &mut self,
        slot: PanelSlot,
        cx: &mut Context<Self>,
    ) -> Result<bool, CoreError> {
        let visible = self.runtime.toggle_panel(slot)?;
        self.sync_right_drawer_side_effects(cx);
        cx.notify();
        Ok(visible)
    }

    /// Opens (or focuses) the `owo ui` webview Session for `surface` in headless simulation mode (`PROG-045`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_open_ui_surface(
        &mut self,
        surface: OwOUiSurface,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        self.open_ui_webview_session(OwOUiWebViewTarget::new(surface, None)?, None, cx)?;
        cx.notify();
        Ok(())
    }

    /// Closes the active artifact tab or webview Session, returning to the Terminal in headless simulation mode (`PROG-045`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_close_center_view(&mut self, cx: &mut Context<Self>) {
        if let Some(session_id) = self.center_webview.active_view().webview_session_id() {
            if let Err(err) = self.close_session_inner(session_id, None, false, cx) {
                self.last_error = Some(err.to_string());
            }
            cx.notify();
        } else if self.center_webview.close_active_tab() {
            self.notify_panels(
                PanelDirtyMask::SIDEBAR
                    .union(PanelDirtyMask::TERMINAL)
                    .union(PanelDirtyMask::SHELL_CHROME),
                cx,
            );
            cx.notify();
        }
    }

    /// Focuses `session_id` in-process, switching Center Stage back to Terminal (keeping open menu tabs) and invalidating the cached terminal snapshot.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_focus_session(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        self.runtime.focus_session(session_id)?;
        if self.center_webview.show_terminal() {
            self.notify_panels(
                PanelDirtyMask::SIDEBAR
                    .union(PanelDirtyMask::TERMINAL)
                    .union(PanelDirtyMask::SHELL_CHROME),
                cx,
            );
        }
        self.invalidate_pane_snapshot(TerminalPaneRole::Center, cx);
        cx.notify();
        Ok(())
    }

    /// Returns the ordered list of live `SessionId`s currently hosted by this simulated shell.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_session_ids(&self) -> Vec<SessionId> {
        self.runtime
            .controller()
            .sessions()
            .iter()
            .map(|session| session.id)
            .collect()
    }

    /// Returns the ordered list of seeded `TicketId`s currently loaded in `TicketsPanelState`.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_ticket_ids(&self) -> Vec<TicketId> {
        self.tickets
            .records
            .iter()
            .map(|record| record.id.clone())
            .collect()
    }

    /// Returns all discovered artifacts across simulated Sessions in newest-first order.
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_discovered_artifacts(&self) -> Vec<DiscoveredArtifact> {
        self.runtime.all_discovered_artifacts()
    }

    /// Returns the fixed Ambient bar animation clock in milliseconds.
    #[cfg(any(test, feature = "sim-harness"))]
    pub const fn sim_ambient_phase_ms(&self) -> u64 {
        self.ambient_sliver.phase_ms()
    }

    /// Triggers the bottom Artifact hover preview for the active Session's discovered artifact titled `title` (`#252`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_activate_artifact_preview(
        &mut self,
        title: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let item = self
            .runtime
            .active_session_artifacts()
            .iter()
            .find(|artifact| artifact.title == title)
            .cloned()
            .ok_or_else(|| format!("active session has no discovered artifact titled `{title}`"))?;
        if let Some(generation) = self.artifact_hover_preview.begin_hover(item.clone()) {
            let _ = self
                .artifact_hover_preview
                .activate_debounced_hover(generation);
        }
        self.activate_debounced_artifact_preview(item, cx);
        Ok(())
    }

    /// Returns the current bottom Artifact hover preview lifecycle state for headless visual tests (`#252`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_artifact_preview_state(&self) -> SimArtifactPreviewState {
        match self
            .artifact_hover_preview
            .active_preview()
            .map(|preview| &preview.status)
        {
            None => SimArtifactPreviewState::Idle,
            Some(ArtifactPreviewStatus::Loading) => SimArtifactPreviewState::Loading,
            Some(ArtifactPreviewStatus::Ready(_)) => SimArtifactPreviewState::Ready,
            Some(ArtifactPreviewStatus::Error(message)) => {
                SimArtifactPreviewState::Error(message.clone())
            }
            Some(ArtifactPreviewStatus::LinkCard) => SimArtifactPreviewState::LinkCard,
        }
    }

    /// Applies a partial `TerminalSettingsUpdate` live in-process without disk persistence (`#263`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_apply_terminal_settings(
        &mut self,
        update: TerminalSettingsUpdate,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.apply_terminal_settings_update(update, cx)
    }

    /// Switches the active built-in Ambient bar preset in-process without disk persistence (`#263`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_set_ambient_preset(&mut self, preset: AmbientPreset, cx: &mut Context<Self>) {
        self.set_ambient_preset(preset, cx);
    }

    /// Enables Debug Mode, opens the Minecraft F3 HUD, and populates deterministic frame timings, PTY metrics, and benchmark results for headless visual smoke verification (`#315`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_seed_debug_hud_fixture(
        &mut self,
        frame_durations_us: &[u32],
        pty_bytes: usize,
        vt_parse_us: u32,
        remote_latency_ms: Option<u32>,
        benchmark_report: DebugBenchmarkSuiteReport,
        cx: &mut Context<Self>,
    ) {
        self.app_settings.debug_mode = true;
        self.runtime.set_debug_mode(true);
        self.debug_hud_open = true;
        self.debug_frame_timings.clear();
        for &us in frame_durations_us {
            self.debug_frame_timings.record_frame_us(us);
        }
        self.debug_pty_tracker.clear();
        let now_ms = self.elapsed_ms();
        self.debug_pty_tracker
            .record_chunk(pty_bytes, vt_parse_us, now_ms);
        self.debug_sim_remote_latency_ms = remote_latency_ms;
        self.debug_benchmark_running = false;
        self.debug_benchmark_report = Some(benchmark_report);
        self.notify_panels(
            PanelDirtyMask::STATUS_BAR.union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
        cx.notify();
    }

    /// Populates simulated `OwO Speak` status, dictations/meetings, and Sentinel Snippets with `speak_installed = true` (`#286`).
    #[cfg(any(test, feature = "sim-harness"))]
    pub fn sim_load_speak_fixture(
        &mut self,
        status: SpeakStatus,
        transcripts: Vec<SpeakTranscriptSummary>,
        snippets: Vec<SpeakSnippet>,
        cx: &mut Context<Self>,
    ) {
        self.speak_installed = true;
        self.addons_state.set_installed(OwOAddonId::Speak, true);
        self.transcripts_panel.loading = false;
        self.transcripts_panel.status = Some(status);
        self.transcripts_panel.transcripts = transcripts;
        self.transcripts_panel.snippets = snippets;
        self.transcripts_panel.selected_detail = None;
        self.transcripts_panel.unavailable_message = None;
        self.transcripts_panel.security_error = None;
        self.transcripts_panel.filter_tab = SpeakFilterTab::Dictation;
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        cx.notify();
    }

    /// Focuses `CockpitShell`'s root `FocusHandle`, blurring the child `TerminalPane` handles (`#665`).
    pub fn sim_focus_shell_root(&self, window: &mut Window) {
        self.focus_handle.focus(window);
    }

    /// Opens the docked `OwO Helper` panel, ensures its simulated session is spawned, and focuses it (`#668`).
    pub fn sim_open_and_focus_helper(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SessionId> {
        self.active_context_override = Some(ContextPluginId::Helper);
        if self
            .runtime
            .controller()
            .active_right_drawer_tab()
            .is_none()
        {
            let _ = self.runtime.toggle_right_drawer();
        }
        let helper_id = self.ensure_docked_helper_session_inner(Some(window), cx)?;
        self.focus_docked_helper_pane(window, cx);
        Some(helper_id)
    }

    /// Focuses the Center Terminal pane using the production `focus_center_terminal` path (`#668`).
    pub fn sim_focus_center_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_center_terminal(window, cx);
    }

    /// Focuses the right-column pure terminal pane (Global Helper or Coupled Browser Driver) (`#679`).
    pub fn sim_focus_docked_helper_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_docked_helper_pane(window, cx);
    }

    /// Selects a non-Helper Purple utility drawer tab (`Tickets`) without closing the right drawer (`#679`).
    pub fn sim_select_tickets_drawer(&mut self, cx: &mut Context<Self>) {
        self.active_context_override = None;
        if self
            .runtime
            .controller()
            .active_right_drawer_tab()
            .is_none()
        {
            let _ = self.runtime.toggle_right_drawer();
        }
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
    }

    /// Opens and focuses a built-in Unified Browser (`WKWebView`) session for headless context-switching tests (`#679`).
    pub fn sim_open_browser_session(
        &mut self,
        surface: MuxBuiltInSurface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<SessionId, CoreError> {
        let (session_id, _) = self.open_built_in_webview_session(surface, Some(window), cx)?;
        self.sync_center_stage_to_active_session(cx);
        self.sync_coupled_agent_driver_for_browser_session(cx);
        Ok(session_id)
    }

    /// Returns `true` when Col 3 is currently in Brass+Brass Coupled Browser Driver mode (`#679`).
    pub fn sim_is_coupled_browser_driver_active(&self) -> bool {
        self.active_coupled_browser_driver_props().is_some()
    }

    /// Returns `true` when the right-column pure terminal (Global Helper or Coupled Driver) is visible (`#679`).
    pub fn sim_is_docked_helper_visible(&self) -> bool {
        self.is_docked_helper_visible()
    }

    /// Returns `(is_docked_helper_focused, handle_is_focused)` for right-column focus diagnostics (`#679`).
    pub fn sim_helper_focus_state(&self, window: &Window, cx: &App) -> (bool, bool) {
        (
            self.is_docked_helper_focused(cx),
            self.helper_terminal_pane
                .read(cx)
                .focus_handle()
                .is_focused(window),
        )
    }

    /// Returns whether the center `TerminalPane`'s native GPUI `FocusHandle` currently holds window focus (`#665`).
    pub fn sim_is_center_pane_focused(&self, window: &Window, cx: &App) -> bool {
        self.center_terminal_pane
            .read(cx)
            .focus_handle()
            .is_focused(window)
    }
    /// Dispatches a `KeyDownEvent` directly into `CockpitShell::handle_key_down` for headless GPUI regression tests (`#665`).
    pub fn sim_dispatch_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_key_down(event, window, cx);
    }

    /// Sets or clears IME marked composition text on the center `TerminalPane` via `EntityInputHandler` (`#665`).
    pub fn sim_set_center_ime_marked_text(
        &mut self,
        text: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui::EntityInputHandler;
        self.center_terminal_pane.update(cx, |pane, pane_cx| {
            if let Some(marked) = text {
                pane.replace_and_mark_text_in_range(None, marked, None, window, pane_cx);
            } else {
                pane.unmark_text(window, pane_cx);
            }
        });
    }

    /// Delivers committed text into the center `TerminalPane` via `EntityInputHandler::replace_text_in_range` (`#665`).
    pub fn sim_replace_center_text(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui::EntityInputHandler;
        self.center_terminal_pane.update(cx, |pane, pane_cx| {
            pane.replace_text_in_range(None, text, window, pane_cx);
        });
    }

    /// Returns `(pending_terminal_focus, pending_helper_focus)` for deferred focus restoration tests (`#665`).
    pub fn sim_pending_focus_flags(&self) -> (bool, bool) {
        (self.pending_terminal_focus, self.pending_helper_focus)
    }

    /// Schedules deferred focus restoration for either the center (`false`) or helper (`true`) pane (`#665`).
    pub fn sim_schedule_pane_focus(&mut self, helper: bool, cx: &mut Context<Self>) {
        let role = if helper {
            TerminalPaneRole::Helper
        } else {
            TerminalPaneRole::Center
        };
        self.schedule_pane_focus(role, cx);
    }

    /// Returns whether the center `TerminalPane` currently has active IME marked text (`#666`).
    pub fn sim_has_center_ime_marked_text(&self, cx: &App) -> bool {
        self.center_terminal_pane.read(cx).has_ime_marked_text()
    }

    /// Focuses `session_id` through the full `focus_session_by_id_with_activation` path including `finish_session_focus_change` (`#666`).
    pub fn sim_focus_session_with_window(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_session_by_id_with_activation(session_id, false, window, cx);
    }

    /// Returns the currently active right-column terminal `SessionId` (session-scoped Coupled Driver or global Helper).
    pub fn sim_helper_session_id(&self) -> Option<SessionId> {
        self.runtime.controller().helper_session_id()
    }

    /// Ensures a docked Helper session exists without opening the Helper panel and returns its `SessionId` (`#666`).
    pub fn sim_ensure_helper_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SessionId> {
        self.ensure_docked_helper_session(window, cx)
    }

    /// Attempts to commit IME text directly into the docked Helper pane (`#666`).
    pub fn sim_commit_helper_ime_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.commit_pane_ime_text(TerminalPaneRole::Helper, text, cx);
    }

    /// Seeds stale `sidebar_context_menu` and `buddy_picker` overlays targeting a non-existent session (`#666`).
    pub fn sim_seed_stale_target_overlays(&mut self, missing_session_id: SessionId) {
        self.sidebar_context_menu = Some((
            SidebarContextMenuTarget::Session(missing_session_id),
            gpui::point(px(16.0), px(16.0)),
        ));
        self.buddy_picker = Some(BuddyCharacterPickerState {
            session_id: missing_session_id,
            anchor_y_px: 16.0,
            selected_pack: IconPackId::default(),
            custom_tab_selected: false,
            selected_local_pack_id: None,
        });
    }

    /// Prunes stale target-bound sidebar overlays in place (`#666`).
    pub fn sim_prune_stale_target_overlays(&mut self) {
        self.prune_stale_target_overlays();
    }

    /// Returns `(sidebar_context_menu_open, buddy_picker_open, has_open_overlay)` (`#666`).
    pub fn sim_overlay_state(&self, cx: &App) -> (bool, bool, bool) {
        (
            self.sidebar_context_menu.is_some(),
            self.buddy_picker.is_some(),
            self.has_open_overlay(cx),
        )
    }

    /// Calls `macos_window::ensure_window_first_responder(window)` against the live headless window (`#666`).
    pub fn sim_ensure_window_first_responder(&self, window: &Window) -> bool {
        macos_window::ensure_window_first_responder(window)
    }
}
