use super::*;

/// Keeps legacy top-level `terminal_font_size_px` and nested `terminal.font_size_px` synchronized on startup.
pub(super) fn sync_app_settings_terminal_font_size(settings: &mut AppSettings) {
    let legacy = clamp_terminal_font_size_px(settings.terminal_font_size_px);
    let nested = clamp_terminal_font_size_px(settings.terminal.font_size_px);
    let resolved = if nested != DEFAULT_TERMINAL_FONT_SIZE_PX {
        nested
    } else {
        legacy
    };
    settings.terminal_font_size_px = resolved;
    settings.terminal.font_size_px = resolved;
}

/// Pure gating helper ensuring cursor blinking arms a timer ONLY when active, focused, visible, and enabled (strictly 0 Hz idle otherwise).
pub(crate) const fn should_blink_terminal_cursor(
    window_is_active: bool,
    terminal_is_focused: bool,
    cursor: Option<TerminalCursor>,
    setting_override: Option<bool>,
) -> bool {
    if !window_is_active || !terminal_is_focused {
        return false;
    }
    let Some(cursor) = cursor else {
        return false;
    };
    if !cursor.visible {
        return false;
    }
    match setting_override {
        Some(flag) => flag,
        None => cursor.blinking,
    }
}

/// Default error banner copy when an errored Session has no recorded `error_message`.
pub(super) const DEFAULT_TERMINAL_SESSION_ERROR_MESSAGE: &str = "Session exited with an error";

/// Pure view model for the persistent terminal error banner shown when the active Session is in `SessionStatus::Error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TerminalErrorBannerSpec {
    pub(super) session_id: SessionId,
    pub(super) host_id: HostId,
    pub(super) message: String,
    pub(super) offer_configure_host: bool,
}

/// Builds the persistent terminal error banner spec for `session` when `session.status == SessionStatus::Error`.
pub(super) fn build_terminal_error_banner_spec(
    session: &owo_mux_core::Session,
) -> Option<TerminalErrorBannerSpec> {
    if session.status != SessionStatus::Error {
        return None;
    }
    let message = session
        .error_message
        .as_deref()
        .map(str::trim)
        .filter(|msg| !msg.is_empty())
        .unwrap_or(DEFAULT_TERMINAL_SESSION_ERROR_MESSAGE)
        .to_string();
    let offer_configure_host = error_should_offer_configure_hosts(&message);
    Some(TerminalErrorBannerSpec {
        session_id: session.id,
        host_id: session.host_id.clone(),
        message,
        offer_configure_host,
    })
}

impl CockpitShell {
    /// Returns the unified `Entity<TerminalPane>` for `role`.
    pub(crate) fn pane_entity(&self, role: TerminalPaneRole) -> &Entity<TerminalPane> {
        match role {
            TerminalPaneRole::Center => &self.center_terminal_pane,
            TerminalPaneRole::Helper => &self.helper_terminal_pane,
        }
    }

    /// Returns `true` when the center stage currently hosts a live interactive terminal canvas.
    pub(super) fn has_active_center_terminal_surface(&self) -> bool {
        self.center_webview.is_terminal()
            && self
                .runtime
                .controller()
                .active_session_id()
                .and_then(|id| self.runtime.controller().session(id))
                .is_some_and(|session| !session.is_external_app() && !session.is_webview())
    }

    /// Returns `true` when keyboard input should route to the docked Right Panel Helper PTY
    /// based on GPUI's native `FocusHandle` state on `helper_terminal_pane`.
    pub(crate) fn is_docked_helper_focused(&self, cx: &App) -> bool {
        self.helper_terminal_pane.read(cx).is_focused()
            && self.is_docked_helper_visible()
            && self.runtime.controller().helper_session_id().is_some()
    }

    /// Returns `true` when the right-column pure terminal (Global Helper or Coupled Browser Driver)
    /// holds GPUI window focus, consulting the live `FocusHandle` directly (`#679`).
    pub(crate) fn is_docked_helper_focused_in_window(&self, window: &Window, cx: &App) -> bool {
        self.is_docked_helper_visible()
            && self.runtime.controller().helper_session_id().is_some()
            && (self.helper_terminal_pane.read(cx).is_focused()
                || self
                    .helper_terminal_pane
                    .read(cx)
                    .focus_handle()
                    .is_focused(window))
    }

    /// Returns which `TerminalPaneRole` currently owns keyboard input (`Helper` when docked Helper is focused, else `Center`).
    pub(super) fn focused_terminal_role(&self, cx: &App) -> TerminalPaneRole {
        if self.is_docked_helper_focused(cx) {
            TerminalPaneRole::Helper
        } else {
            TerminalPaneRole::Center
        }
    }

    /// Resolves the active `SessionId` for `role` (`active_session_id` for `Center`, `helper_session_id` for `Helper`).
    pub(crate) fn pane_session_id(&self, role: TerminalPaneRole) -> Option<SessionId> {
        role.session_id(self.runtime.controller())
    }

    /// Focuses the Center Terminal pane's native GPUI `FocusHandle` when a center terminal surface is active,
    /// otherwise focuses the shell root handle so global shortcuts remain reachable (natively blurring Helper).
    pub(super) fn focus_center_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let has_surface = self.has_active_center_terminal_surface();
        if has_surface {
            self.center_terminal_pane
                .read(cx)
                .focus_handle()
                .focus(window);
            let _ = macos_window::ensure_window_first_responder(window);
        } else {
            self.focus_handle.focus(window);
        }
        // Invalidate both cached terminal panels so GPUI's `AnyView::cached` `reuse_paint`
        // drops any stale `Helper` `EntityInputHandler` and registers `Center` on the next frame (`#668`).
        self.notify_panels(
            PanelDirtyMask::TERMINAL.union(PanelDirtyMask::RIGHT_DRAWER),
            cx,
        );
        owo_mux_core::log_input_debug(&owo_mux_core::InputDebugEvent {
            source: "input.focus_center",
            focused_pane: if has_surface { "center" } else { "shell_root" },
            key_kind: owo_mux_core::InputKeyKind::FocusChange,
            ime_active: has_surface && !self.has_open_overlay(cx),
            handled: true,
            drop_reason: None,
        });
    }

    /// Called via deferred notification when a `TerminalPane`'s native GPUI `FocusHandle` gains or loses focus.
    pub(crate) fn on_terminal_pane_focus_changed(
        &mut self,
        role: TerminalPaneRole,
        focused: bool,
        cx: &mut Context<Self>,
    ) {
        if focused {
            let now_ms = self.elapsed_ms();
            self.reset_pane_cursor_blink_solid(role, now_ms, cx);
        } else if !self.center_terminal_pane.read(cx).is_focused()
            && !self.helper_terminal_pane.read(cx).is_focused()
        {
            self.mouse_hidden_while_typing = false;
        }
        owo_mux_core::log_input_debug(&owo_mux_core::InputDebugEvent {
            source: "input.pane_focus_changed",
            focused_pane: match role {
                TerminalPaneRole::Center => "center",
                TerminalPaneRole::Helper => "helper",
            },
            key_kind: owo_mux_core::InputKeyKind::FocusChange,
            ime_active: focused && !self.has_open_overlay(cx),
            handled: true,
            drop_reason: if focused { None } else { Some("pane_blurred") },
        });
        self.reschedule_deadline_timer(cx);
        self.notify_panels(
            PanelDirtyMask::TERMINAL.union(PanelDirtyMask::RIGHT_DRAWER),
            cx,
        );
    }

    /// Marks `role`'s cached snapshot dirty without dropping the last painted frame.
    pub(crate) fn mark_pane_snapshot_dirty(&self, role: TerminalPaneRole, cx: &mut Context<Self>) {
        self.pane_entity(role)
            .update(cx, |pane, _| pane.snapshot_dirty = true);
    }

    /// Drops and dirties `role`'s cached snapshot so the next prepaint/read fetches a fresh snapshot.
    pub(super) fn invalidate_pane_snapshot(&self, role: TerminalPaneRole, cx: &mut Context<Self>) {
        self.pane_entity(role)
            .update(cx, |pane, _| pane.invalidate_snapshot());
    }

    /// Drops and dirties cached snapshots on both Center and Helper terminal panes.
    pub(super) fn invalidate_all_pane_snapshots(&self, cx: &mut Context<Self>) {
        self.invalidate_pane_snapshot(TerminalPaneRole::Center, cx);
        self.invalidate_pane_snapshot(TerminalPaneRole::Helper, cx);
    }

    /// Resets the shaped-row glyph caches on both Center and Helper terminal panes (e.g. on theme or font change).
    pub(super) fn clear_all_shaped_row_caches(&self, cx: &mut Context<Self>) {
        for role in [TerminalPaneRole::Center, TerminalPaneRole::Helper] {
            self.pane_entity(role).update(cx, |pane, _| {
                *pane.shaped_row_cache.borrow_mut() = ShapedRowCache::new();
            });
        }
    }

    /// Ends any active drag, reported mouse button (emitting Release first), or context menu interaction on both terminal panes.
    pub(super) fn end_all_pane_interactions(&mut self, cx: &mut Context<Self>) {
        for role in [TerminalPaneRole::Center, TerminalPaneRole::Helper] {
            self.release_reported_mouse_and_end_interaction(role, cx);
        }
    }

    /// Dismisses any open terminal context menu across both Center and Helper panes, returning `true` if one was open.
    pub(crate) fn dismiss_all_terminal_context_menus(&self, cx: &mut Context<Self>) -> bool {
        let center_closed = self
            .center_terminal_pane
            .update(cx, |pane, _| pane.selection.dismiss_context_menu());
        let helper_closed = self
            .helper_terminal_pane
            .update(cx, |pane, _| pane.selection.dismiss_context_menu());
        center_closed || helper_closed
    }

    /// Returns the `(role, menu_state)` of whichever terminal pane currently has an open context menu, if any.
    pub(super) fn open_terminal_context_menu(
        &self,
        cx: &App,
    ) -> Option<(TerminalPaneRole, TerminalContextMenuState)> {
        let center_id = self.pane_session_id(TerminalPaneRole::Center);
        if let Some(menu) = self
            .center_terminal_pane
            .read(cx)
            .selection
            .context_menu_for(center_id)
        {
            return Some((TerminalPaneRole::Center, menu.clone()));
        }
        let helper_id = self.pane_session_id(TerminalPaneRole::Helper);
        if self.is_docked_helper_visible()
            && let Some(menu) = self
                .helper_terminal_pane
                .read(cx)
                .selection
                .context_menu_for(helper_id)
        {
            return Some((TerminalPaneRole::Helper, menu.clone()));
        }
        None
    }

    /// Resets `role`'s cursor to solid-visible and re-arms its next half-period blink deadline when active.
    pub(super) fn reset_pane_cursor_blink_solid(
        &self,
        role: TerminalPaneRole,
        now_ms: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        let window_is_active = self.window_is_active;
        let cursor_blink = self.app_settings.terminal.cursor_blink;
        self.pane_entity(role).update(cx, |pane, _| {
            pane.reset_cursor_blink_solid(now_ms, window_is_active, cursor_blink)
        })
    }

    /// Resets cursor blink to solid-visible on whichever terminal pane currently holds focus.
    pub(super) fn reset_focused_pane_cursor_blink_solid(
        &self,
        now_ms: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        let role = self.focused_terminal_role(cx);
        self.reset_pane_cursor_blink_solid(role, now_ms, cx)
    }

    /// Returns `true` when `role`'s `TerminalPane` is currently mounted and visible on screen.
    pub(super) fn is_pane_mounted(&self, role: TerminalPaneRole) -> bool {
        match role {
            TerminalPaneRole::Center => self.has_active_center_terminal_surface(),
            TerminalPaneRole::Helper => {
                self.is_docked_helper_visible()
                    && self.runtime.controller().helper_session_id().is_some()
            }
        }
    }

    /// Returns the earliest cursor-blink deadline across mounted Center and Helper panes, or `None` when strictly 0 Hz idle.
    pub(super) fn next_cursor_blink_deadline_ms(&self, now_ms: u64, cx: &App) -> Option<u64> {
        let window_is_active = self.window_is_active;
        let cursor_blink = self.app_settings.terminal.cursor_blink;
        [TerminalPaneRole::Center, TerminalPaneRole::Helper]
            .into_iter()
            .filter(|&role| self.is_pane_mounted(role))
            .filter_map(|role| {
                let pane = self.pane_entity(role).read(cx);
                pane.should_blink_cursor(window_is_active, cursor_blink)
                    .then(|| {
                        pane.cursor_blink_next_toggle_ms
                            .unwrap_or_else(|| now_ms.saturating_add(CURSOR_BLINK_HALF_PERIOD_MS))
                    })
            })
            .min()
    }

    /// Advances cursor blink phase for `role` during a deadline tick, returning the dirty mask to repaint if toggled.
    /// Clears blink state immediately when `role` is unmounted or hidden so 0 Hz idle holds strictly.
    pub(super) fn tick_pane_cursor_blink(
        &self,
        role: TerminalPaneRole,
        now_ms: u64,
        cx: &mut Context<Self>,
    ) -> PanelDirtyMask {
        let mounted = self.is_pane_mounted(role);
        let window_is_active = self.window_is_active;
        let cursor_blink = self.app_settings.terminal.cursor_blink;
        let dirty = self.pane_entity(role).update(cx, |pane, _| {
            if mounted && pane.should_blink_cursor(window_is_active, cursor_blink) {
                match pane.cursor_blink_next_toggle_ms {
                    Some(deadline) if now_ms >= deadline => {
                        pane.cursor_blink_visible = !pane.cursor_blink_visible;
                        pane.cursor_blink_next_toggle_ms =
                            Some(now_ms.saturating_add(CURSOR_BLINK_HALF_PERIOD_MS));
                        true
                    }
                    None => {
                        pane.cursor_blink_next_toggle_ms =
                            Some(now_ms.saturating_add(CURSOR_BLINK_HALF_PERIOD_MS));
                        false
                    }
                    Some(_) => false,
                }
            } else {
                pane.cursor_blink_next_toggle_ms = None;
                if !pane.cursor_blink_visible {
                    pane.cursor_blink_visible = true;
                    mounted
                } else {
                    false
                }
            }
        });
        if dirty {
            role.dirty_mask()
        } else {
            PanelDirtyMask::NONE
        }
    }

    /// Returns the active terminal row line height in logical pixels derived from `font_size_px` and `line_height_percent`.
    pub(crate) fn active_terminal_line_height_px(&self) -> f32 {
        self.app_settings.terminal.effective_line_height_px()
    }

    /// Builds the live per-frame `TerminalRenderConfig` reflecting `app_settings.terminal` and `cursor_blink_visible`.
    pub(crate) fn terminal_render_config(
        &self,
        cursor_blink_visible: bool,
    ) -> TerminalRenderConfig {
        TerminalRenderConfig::from_terminal_settings(
            &self.app_settings.terminal,
            cursor_blink_visible,
        )
    }

    /// Builds lightweight read-only rendering props for `role` during `TerminalPane::render`.
    pub(crate) fn terminal_pane_render_props(
        &self,
        role: TerminalPaneRole,
        cursor_blink_visible: bool,
    ) -> TerminalPaneRenderProps {
        let colors = self.theme_colors;
        let render_config = self.terminal_render_config(cursor_blink_visible);
        let effective_terminal_bg = self.app_settings.terminal.to_vt_config(&colors).default_bg;
        let active_error_banner = (role == TerminalPaneRole::Center)
            .then(|| {
                self.runtime
                    .controller()
                    .active_session_id()
                    .and_then(|id| self.runtime.controller().session(id))
                    .and_then(build_terminal_error_banner_spec)
            })
            .flatten()
            .is_some();
        let has_open_overlay = self.has_open_modal_overlay()
            || self.sidebar_context_menu.is_some()
            || self.tickets.has_open_runbook_popover();
        let share_mode = match role {
            TerminalPaneRole::Center => self
                .runtime
                .controller()
                .active_session_id()
                .and_then(|id| self.runtime.controller().session(id))
                .map(|session| session.share_mode.clone())
                .unwrap_or_default(),
            TerminalPaneRole::Helper => self
                .runtime
                .controller()
                .helper_session_id()
                .and_then(|id| self.runtime.controller().session(id))
                .map(|session| session.share_mode.clone())
                .unwrap_or_default(),
        };
        TerminalPaneRenderProps {
            colors,
            render_config,
            effective_terminal_bg,
            mouse_hidden_while_typing: self.mouse_hidden_while_typing,
            ambient_top_inset: self.ambient_sliver.is_visible() && !active_error_banner,
            native_drag_hover: self.native_drag_hover_target == Some(role.drop_target()),
            has_open_overlay,
            share_mode,
        }
    }

    /// Pushes the resolved `TerminalVtConfig` and `macos_option_as_alt` live into every active terminal backend.
    pub(super) fn sync_terminal_vt_config(&mut self) {
        let vt_config = self.app_settings.terminal.to_vt_config(&self.theme_colors);
        self.runtime.apply_terminal_config(vt_config);
        self.runtime
            .set_option_as_alt(self.app_settings.terminal.macos_option_as_alt);
    }

    /// Finalizes any `app_settings.terminal` mutation with live VT sync, cache invalidation, PTY resize, timer sync, and persistence.
    pub(super) fn finish_terminal_settings_change(
        &mut self,
        before: &TerminalSettings,
        cx: &mut Context<Self>,
    ) {
        self.finish_terminal_settings_change_with_persist(before, true, cx);
    }

    /// Finalizes a live `app_settings.terminal` mutation, optionally skipping `settings.json` persistence
    /// (used for in-memory Ghostty config overlay hot-reloads).
    pub(super) fn finish_terminal_settings_change_with_persist(
        &mut self,
        before: &TerminalSettings,
        persist: bool,
        cx: &mut Context<Self>,
    ) {
        let after = &self.app_settings.terminal;
        let layout_changed = before.font_family != after.font_family
            || before.font_size_px != after.font_size_px
            || before.line_height_percent != after.line_height_percent
            || before.cell_height_adjust_px != after.cell_height_adjust_px
            || before.padding_x_px != after.padding_x_px
            || before.padding_y_px != after.padding_y_px;
        let font_metrics_changed =
            before.font_family != after.font_family || before.font_size_px != after.font_size_px;

        self.sync_terminal_vt_config();
        self.clear_all_shaped_row_caches(cx);
        self.invalidate_all_pane_snapshots(cx);

        if font_metrics_changed {
            self.cached_cell_width = None;
        }
        if layout_changed {
            for role in [TerminalPaneRole::Center, TerminalPaneRole::Helper] {
                self.pane_entity(role).update(cx, |pane, _| {
                    pane.selection.clear();
                    pane.selection.dismiss_context_menu();
                    pane.scroll.reset();
                });
            }
        }
        if !self.app_settings.terminal.mouse_hide_while_typing {
            self.mouse_hidden_while_typing = false;
        }
        let now_ms = self.elapsed_ms();
        self.reset_focused_pane_cursor_blink_solid(now_ms, cx);
        self.reschedule_deadline_timer(cx);
        if persist {
            self.persist_settings_now();
        }
        cx.notify();
    }

    /// Applies a partial `TerminalSettingsUpdate` live across VT backends, renderer caches, input handlers, and `settings.json`.
    pub(crate) fn apply_terminal_settings_update(
        &mut self,
        update: TerminalSettingsUpdate,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some(ref raw_family) = update.font_family {
            let _ = validate_font_family(raw_family).map_err(|err| err.to_string())?;
        }
        let before = self.app_settings.terminal.clone();
        self.ghostty_config.user_overrides.merge_from(&update);
        self.app_settings.terminal = owo_mux_core::resolve_effective_terminal_settings(
            self.ghostty_config.overlay.as_ref(),
            &self.ghostty_config.user_overrides,
        );
        self.app_settings.terminal_font_size_px = self.app_settings.terminal.font_size_px;
        self.finish_terminal_settings_change(&before, cx);
        Ok(())
    }

    /// Resets explicit user terminal overrides back to defaults (restoring Ghostty overlay or defaults live).
    pub(crate) fn reset_terminal_settings(&mut self, cx: &mut Context<Self>) {
        let before = self.app_settings.terminal.clone();
        self.ghostty_config.user_overrides = TerminalSettingsUpdate::default();
        self.app_settings.terminal = owo_mux_core::resolve_effective_terminal_settings(
            self.ghostty_config.overlay.as_ref(),
            &self.ghostty_config.user_overrides,
        );
        self.app_settings.terminal_font_size_px = self.app_settings.terminal.font_size_px;
        self.finish_terminal_settings_change(&before, cx);
    }

    /// Sets the terminal monospace font size (clamped `9..=28 px`), mirrors `app_settings.terminal.font_size_px`,
    /// clears shaped-row caches, immediately resizes PTY/tmux viewports when window geometry is available,
    /// persists `settings.json`, and notifies observers.
    pub(crate) fn set_terminal_font_size_px(
        &mut self,
        next_px: u8,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let clamped = clamp_terminal_font_size_px(next_px);
        let current = clamp_terminal_font_size_px(self.app_settings.terminal.font_size_px);
        if clamped == current
            && self.app_settings.terminal_font_size_px == clamped
            && self.app_settings.terminal.font_size_px == clamped
        {
            return;
        }
        self.ghostty_config.user_overrides.font_size_px = Some(clamped);
        self.app_settings.terminal_font_size_px = clamped;
        self.app_settings.terminal.font_size_px = clamped;
        self.cached_cell_width = None;
        self.clear_all_shaped_row_caches(cx);
        for role in [TerminalPaneRole::Center, TerminalPaneRole::Helper] {
            self.pane_entity(role).update(cx, |pane, _| {
                pane.selection.clear();
                pane.selection.dismiss_context_menu();
                pane.scroll.reset();
                pane.invalidate_snapshot();
            });
        }

        if let Some(window) = window {
            for role in [TerminalPaneRole::Center, TerminalPaneRole::Helper] {
                if let Some(bounds) = self.pane_entity(role).read(cx).selection.canvas_bounds() {
                    let _ = self.prepaint_terminal_pane(role, bounds, window, cx);
                }
            }
        }

        self.persist_settings_now();
        cx.notify();
    }

    /// Increases terminal font size by one step (`Cmd+` / `Cmd=`), clamped to `28 px`.
    pub(crate) fn zoom_in_terminal_font(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let next = clamp_terminal_font_size_px(
            clamp_terminal_font_size_px(self.app_settings.terminal_font_size_px)
                .saturating_add(TERMINAL_FONT_SIZE_STEP_PX),
        );
        self.set_terminal_font_size_px(next, window, cx);
    }

    /// Decreases terminal font size by one step (`Cmd-`), clamped to `9 px`.
    pub(crate) fn zoom_out_terminal_font(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let next = clamp_terminal_font_size_px(
            clamp_terminal_font_size_px(self.app_settings.terminal_font_size_px)
                .saturating_sub(TERMINAL_FONT_SIZE_STEP_PX),
        );
        self.set_terminal_font_size_px(next, window, cx);
    }

    /// Resets terminal font size to `DEFAULT_TERMINAL_FONT_SIZE_PX` (`13 px`, `Cmd+0`).
    pub(crate) fn reset_terminal_font_size(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.set_terminal_font_size_px(DEFAULT_TERMINAL_FONT_SIZE_PX, window, cx);
    }

    /// Performs a global `Cmd+R` full live refresh: clears terminal caches/selection, immediately reconciles
    /// all live Sessions' status/subagents/context/cwd/liveness, forces an active-terminal hard redraw
    /// (`SIGWINCH` bounce + tmux resync with redraw suppression), bypasses `agy` usage cooldown to probe fresh
    /// plan usage, `agy` `transcript.jsonl` context %, and System Monitor metrics, and syncs Tickets.
    pub(crate) fn refresh_all_and_redraw_terminal(&mut self, cx: &mut Context<Self>) {
        self.clear_all_shaped_row_caches(cx);
        for role in [TerminalPaneRole::Center, TerminalPaneRole::Helper] {
            self.pane_entity(role).update(cx, |pane, _| {
                pane.selection.clear();
                pane.selection.dismiss_context_menu();
                pane.invalidate_snapshot();
            });
        }
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        let mut tracking_changed = false;
        match self.runtime.force_refresh_all_session_tracking() {
            Ok(changed) => tracking_changed = changed,
            Err(err) => {
                self.set_last_error("cockpit.terminal_surface", err.to_string());
            }
        }
        if let Err(err) = self.runtime.hard_redraw_active_session() {
            self.set_last_error("cockpit.terminal_surface", err.to_string());
        }
        self.pty_wakeup_signal.signal();
        if self.sim_mode {
            #[cfg(any(test, feature = "sim-harness"))]
            if let Some(monitor) = self.system_monitor.as_mut() {
                let selected_host_id = monitor.selected_host_id().clone();
                if let Some(snapshot) = self.sim_system_metrics.get(&selected_host_id).cloned() {
                    monitor.apply_snapshot(snapshot);
                    let _ = self.push_built_in_webview_snapshot_if_active(true);
                }
            }
        } else {
            invalidate_all_agy_usage_caches();
            self.invalidate_active_status_bar_caches(true);
            tracking_changed |= self.poll_local_claude_hook_telemetry(self.elapsed_ms());
            self.trigger_full_refresh_background_probes(cx);
            self.reconcile_active_session_artifacts(true, cx);
            self.refresh_local_addon_statuses(cx);
            self.reload_configured_apps(cx);
            if self.should_probe_speak_bridge() {
                self.refresh_speak_transcripts_inner(true, true, cx);
            }
        }
        self.refresh_tickets(cx);
        self.notify_panels(refresh_all_panel_dirty_mask(tracking_changed), cx);
        if tracking_changed {
            let _ = self.push_built_in_webview_snapshot_if_active(false);
        }
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();
    }

    /// Returns the cached monospace cell advance width, re-measuring via CoreText only on scale-factor, font-size, or font-family changes.
    pub(crate) fn cached_or_measure_cell_width(&mut self, window: &mut Window) -> Pixels {
        let scale_bits = window.scale_factor().to_bits();
        let render_config = self.terminal_render_config(true);
        let font_bits = render_config.sanitized_font_size_px().to_bits();
        let family_hash = render_config.font_family_hash();
        if let Some((cached_scale, cached_font, cached_family, width)) = self.cached_cell_width
            && cached_scale == scale_bits
            && cached_font == font_bits
            && cached_family == family_hash
        {
            return width;
        }
        let measured = measure_cell_width_with_config(window, &render_config);
        self.cached_cell_width = Some((scale_bits, font_bits, family_hash, measured));
        measured
    }

    /// Refreshes `role`'s `cached_snapshot` from its terminal engine when marked dirty or uninitialized, returning `false` on error.
    pub(super) fn ensure_fresh_pane_snapshot(
        &mut self,
        role: TerminalPaneRole,
        cx: &mut Context<Self>,
    ) -> bool {
        let needs_refresh = {
            let pane = self.pane_entity(role).read(cx);
            pane.snapshot_dirty || pane.cached_snapshot.is_none()
        };
        if !needs_refresh {
            return true;
        }
        self.pane_entity(role).update(cx, |pane, _| {
            pane.cached_snapshot = None;
            pane.scroll.prune_below_edge_cache();
        });
        let fetch_result = match role {
            TerminalPaneRole::Center => self.runtime.active_snapshot_shared(),
            TerminalPaneRole::Helper => match self.pane_session_id(TerminalPaneRole::Helper) {
                Some(helper_id) => self.runtime.snapshot_session_shared(helper_id),
                None => Ok(None),
            },
        };
        match fetch_result {
            Ok(snapshot) => {
                self.pane_entity(role).update(cx, |pane, _| {
                    pane.cached_snapshot = snapshot;
                    pane.snapshot_dirty = false;
                });
                true
            }
            Err(err) => {
                self.set_last_error("cockpit.terminal_surface", err.to_string());
                false
            }
        }
    }

    /// Renders the center full-height raw Terminal canvas (plus top error banner, floating drop-staging overlay, or empty-state prompt).
    pub(super) fn render_terminal_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.theme_colors;
        let effective_terminal_bg = self.app_settings.terminal.to_vt_config(&colors).default_bg;
        let ambient_visible = self.ambient_sliver.is_visible();
        let active_session_id = self.runtime.controller().active_session_id();
        let active_external_app = active_session_id.and_then(|id| {
            self.runtime
                .controller()
                .session(id)
                .filter(|session| session.is_external_app())
                .map(|session| {
                    (
                        session.id,
                        session.title.clone(),
                        session.status,
                        session
                            .external_app
                            .as_ref()
                            .and_then(|target| target.subtitle.clone()),
                        session
                            .external_app
                            .as_ref()
                            .and_then(|target| target.surface.clone()),
                    )
                })
        });
        let has_active_session = active_session_id.is_some();
        let active_is_webview = active_session_id
            .and_then(|id| self.runtime.controller().session(id))
            .is_some_and(owo_mux_core::Session::is_webview);
        let has_active_terminal_session =
            has_active_session && active_external_app.is_none() && !active_is_webview;
        let active_error_banner = has_active_terminal_session
            .then(|| {
                active_session_id
                    .and_then(|id| self.runtime.controller().session(id))
                    .and_then(build_terminal_error_banner_spec)
            })
            .flatten();
        let has_active_error_banner = active_error_banner.is_some();
        let native_drag_hover =
            self.native_drag_hover_target == Some(macos_window::TerminalDropTarget::CenterTerminal);
        let active_drop_hosts: Vec<&str> = self
            .in_flight_remote_drops
            .values()
            .map(String::as_str)
            .collect();
        let drop_status_banner = format_staging_status_banner(&active_drop_hosts);

        let active_session = active_session_id
            .and_then(|id| self.runtime.controller().session(id));
        let active_session_title = active_session
            .map(|session| session.title.clone())
            .unwrap_or_else(|| "Terminal".to_string());
        let active_session_is_remote = active_session
            .is_some_and(|session| session.host_id != *self.runtime.local_host_id());
        let active_session_status = active_session.map(|session| session.status);
        let center_sub_bar = div()
            .id("center-session-sub-bar")
            .flex_shrink_0()
            .w_full()
            .h(px(crate::theme::ROW2_SUB_BAR_HEIGHT_PX))
            .px_3()
            .bg(rgb(colors.bg_panel))
            .border_b_1()
            .border_color(rgb(colors.border_subtle))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .overflow_hidden()
                    .child(if active_session_is_remote {
                        crate::panels::render_session_remote_icon(colors.accent_primary, 14.0)
                    } else {
                        crate::panels::render_session_terminal_icon(colors.accent_primary, 14.0)
                    })
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(colors.text_primary))
                            .child(active_session_title),
                    )
                    .when_some(active_session_status, |el, status| {
                        el.child(
                            div()
                                .id("center-session-status-dot")
                                .flex_shrink_0()
                                .size(px(6.0))
                                .rounded(px(3.0))
                                .bg(rgb(crate::panels::status_color(status, colors))),
                        )
                    }),
            );

        let shell_for_drop_bounds = cx.entity().clone();
        let center_drop_bounds_tracker = canvas(
            move |bounds, _window, cx| {
                shell_for_drop_bounds.update(cx, |shell, cx| {
                    shell.record_center_drop_bounds(bounds, cx);
                });
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0();

        div()
            .id("center-terminal-panel")
            .relative()
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(effective_terminal_bg))
            .when(native_drag_hover, |el| {
                el.border_2().border_color(rgb(colors.border_accent))
            })
            .overflow_hidden()
            .child(center_drop_bounds_tracker)
            .child(center_sub_bar)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, window, cx| {
                    shell.focus_center_terminal(window, cx);
                    shell.dismiss_transient_overlays(cx);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_scroll_wheel(cx.listener(|shell, event, _window, cx| {
                shell.handle_pane_scroll_wheel(TerminalPaneRole::Center, event, cx);
            }))
            .when_some(active_error_banner, |el, spec| {
                let retry_session_id = spec.session_id;
                let retry_host_id = spec.host_id.clone();
                let copy_message = spec.message.clone();
                let close_session_id = spec.session_id;
                el.child(
                    div()
                        .id("terminal-session-error-banner")
                        .flex_shrink_0()
                        .mx_3()
                        .mt(px(if ambient_visible {
                            AMBIENT_TERMINAL_TOP_INSET_PX + 8.0
                        } else {
                            12.0
                        }))
                        .mb_2()
                        .px_3()
                        .py_2p5()
                        .rounded_md()
                        .bg(rgb(colors.bg_panel))
                        .border_1()
                        .border_color(rgb(colors.status_error))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_, _, _, cx| {
                                cx.stop_propagation();
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.status_error))
                                .child(format!("Session Error · Host: {}", spec.host_id)),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .whitespace_normal()
                                .text_xs()
                                .text_color(rgb(colors.text_primary))
                                .child(spec.message),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .id("terminal-error-retry-button")
                                        .px_2p5()
                                        .py_1()
                                        .rounded_sm()
                                        .border_1()
                                        .border_color(rgb(colors.border_accent))
                                        .bg(rgb(colors.bg_surface))
                                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                        .cursor_pointer()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(colors.text_primary))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |shell, _, window, cx| {
                                                cx.stop_propagation();
                                                shell.retry_errored_session(
                                                    retry_session_id,
                                                    retry_host_id.clone(),
                                                    window,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child("Retry / Respawn"),
                                )
                                .child(
                                    div()
                                        .id("terminal-error-copy-button")
                                        .px_2p5()
                                        .py_1()
                                        .rounded_sm()
                                        .border_1()
                                        .border_color(rgb(colors.border_subtle))
                                        .bg(rgb(colors.bg_surface))
                                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(rgb(colors.text_primary))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |shell, _, _, cx| {
                                                cx.stop_propagation();
                                                shell.clipboard_writer.write(copy_message.clone());
                                                cx.notify();
                                            }),
                                        )
                                        .child("Copy Error"),
                                )
                                .when(spec.offer_configure_host, |row| {
                                    row.child(
                                        div()
                                            .id("terminal-error-configure-host-button")
                                            .px_2p5()
                                            .py_1()
                                            .rounded_sm()
                                            .border_1()
                                            .border_color(rgb(colors.border_subtle))
                                            .bg(rgb(colors.bg_surface))
                                            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                            .cursor_pointer()
                                            .text_xs()
                                            .text_color(rgb(colors.text_primary))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|shell, _, window, cx| {
                                                    cx.stop_propagation();
                                                    shell.open_mux_settings(Some(window), cx);
                                                }),
                                            )
                                            .child("Configure Host"),
                                    )
                                })
                                .child(
                                    div()
                                        .id("terminal-error-close-button")
                                        .px_2p5()
                                        .py_1()
                                        .rounded_sm()
                                        .border_1()
                                        .border_color(rgb(colors.status_error))
                                        .bg(rgb(colors.bg_surface))
                                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(rgb(colors.status_error))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |shell, _, window, cx| {
                                                cx.stop_propagation();
                                                shell.close_session_by_id(
                                                    close_session_id,
                                                    window,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child("Close Session"),
                                ),
                        ),
                )
            })
            .child(
                if let Some((ext_session_id, ext_title, ext_status, ext_subtitle, ext_surface)) =
                    active_external_app
                {
                    let shell_for_bounds = cx.entity().clone();
                    let bounds_tracker = canvas(
                        move |bounds, window, cx| {
                            shell_for_bounds.update(cx, |shell, cx| {
                                shell.record_stage_local_bounds(bounds, cx);
                                shell.sync_stage_rect_from_window(window);
                            });
                        },
                        |_, (), _, _| {},
                    )
                    .absolute()
                    .inset_0();
                    let status_text = match ext_status {
                        SessionStatus::Running => "Running",
                        SessionStatus::NeedsAttention => "Needs Attention",
                        SessionStatus::Error => "Error",
                        SessionStatus::Stopped => "Stopped",
                    };
                    let status_color = match ext_status {
                        SessionStatus::Running => colors.status_running,
                        SessionStatus::NeedsAttention => colors.status_attention,
                        SessionStatus::Error => colors.status_error,
                        SessionStatus::Stopped => colors.text_muted,
                    };
                    let focus_button_label = if ext_surface.is_some() {
                        "Open Surface"
                    } else {
                        "Focus App"
                    };
                    div()
                        .id("external-app-stage-placeholder")
                        .relative()
                        .flex_1()
                        .w_full()
                        .min_h_0()
                        .when(ambient_visible && !has_active_error_banner, |el| {
                            el.pt(px(AMBIENT_TERMINAL_TOP_INSET_PX))
                        })
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_3()
                        .child(bounds_tracker)
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .child(format!("External App · {ext_title}")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_sm()
                                .text_color(rgb(status_color))
                                .child(status_text)
                                .when_some(ext_subtitle, |el, sub| {
                                    el.child(
                                        div()
                                            .text_color(rgb(colors.text_secondary))
                                            .child(format!("· {sub}")),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .id("external-app-focus-button")
                                .px_3()
                                .py_1p5()
                                .rounded_md()
                                .border_1()
                                .border_color(rgb(colors.border_accent))
                                .bg(rgb(colors.bg_surface))
                                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                .cursor_pointer()
                                .text_sm()
                                .text_color(rgb(colors.text_primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |shell, _, window, cx| {
                                        cx.stop_propagation();
                                        if let Some(surface_target) = ext_surface.clone() {
                                            if let Err(err) = shell
                                                .open_external_app_surface_target(
                                                    ext_session_id,
                                                    surface_target,
                                                    Some(window),
                                                    cx,
                                                )
                                            {
                                                shell.set_last_error("cockpit.terminal_surface", err.to_string());
                                            }
                                        } else {
                                            shell.activate_external_app_for_session(ext_session_id);
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(focus_button_label),
                        )
                        .into_any_element()
                } else if has_active_session {
                    self.center_terminal_pane.clone().into_any_element()
                } else {
                    crate::panels::render_empty_state_panel(
                        crate::panels::EmptyStatePanelSpec {
                            id: "terminal-empty-placeholder",
                            heading: None,
                            body: gpui::SharedString::from(
                                "Press ⌘N to start a local interactive Terminal Session.",
                            ),
                            action_id: "terminal-empty-new-session-button",
                            action_label: "New Session",
                            action_tooltip: "Start a new local interactive Terminal Session (⌘N)",
                            action_border_color: None,
                        },
                        colors,
                        |shell, window, cx| shell.spawn_new_session(window, cx),
                        cx,
                    )
                    .into_any_element()
                },
            )
            .when_some(drop_status_banner, |el, status_msg| {
                el.child(
                    div()
                        .id("terminal-file-drop-status")
                        .absolute()
                        .top_2()
                        .right_3()
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(colors.bg_surface_active))
                        .border_1()
                        .border_color(rgb(colors.border_accent))
                        .shadow_md()
                        .text_xs()
                        .text_color(rgb(colors.text_primary))
                        .child(status_msg),
                )
            })
    }
}
