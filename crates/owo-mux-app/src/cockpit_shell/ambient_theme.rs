use super::*;

/// In-memory Ghostty config overlay state paired with sparse explicit user overrides and live `kqueue` watcher.
#[derive(Default)]
pub(super) struct GhosttyConfigOverlayState {
    pub(super) candidate_paths: Vec<PathBuf>,
    pub(super) overlay: Option<TerminalSettingsUpdate>,
    pub(super) user_overrides: TerminalSettingsUpdate,
    pub(super) _watcher: Option<GhosttyConfigWatcher>,
}

/// Loads the first existing Ghostty config from `candidate_paths` into an in-memory overlay update.
pub(super) fn load_ghostty_overlay_from_candidates(
    candidate_paths: &[PathBuf],
) -> Option<TerminalSettingsUpdate> {
    let active = owo_mux_core::find_active_ghostty_config_path(candidate_paths)?;
    match owo_mux_core::load_ghostty_config_snapshot(active) {
        Ok(snapshot) => Some(snapshot.update),
        Err(err) => {
            eprintln!(
                "owo-mux: Ghostty config overlay load warning ({}): {err}",
                active.display()
            );
            None
        }
    }
}

/// Pure outcome of a live theme update separating in-memory token changes from persisted `settings.json` changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ResolvedThemeTransition {
    /// Active `ThemePreset` after applying the update.
    pub(super) preset: ThemePreset,
    /// Active custom Needs-Attention override after applying the update (`None` = palette default).
    pub(super) attention_color: Option<u32>,
    /// Fully resolved live `ThemeColors` palette.
    pub(super) colors: ThemeColors,
    /// `true` when persisted fields (`preset` or `attention_color`) changed and require writing `settings.json`.
    pub(super) settings_changed: bool,
}

/// Pure transition computing the next live theme state when Settings, Command Palette,
/// or `ControlCommand::SetTheme` mutates theme state, returning `None` on no-op updates (`RULE-024`, `RULE-027`).
pub(super) fn resolve_next_theme_state(
    current_preset: ThemePreset,
    current_attention_color: Option<u32>,
    current_colors: ThemeColors,
    next_preset: Option<ThemePreset>,
    next_attention_color: Option<Option<u32>>,
    overrides: Option<&ThemeOverrides>,
) -> Option<ResolvedThemeTransition> {
    let resolved_preset = next_preset.unwrap_or(current_preset);
    let resolved_attention = next_attention_color.unwrap_or(current_attention_color);
    let mut next_colors = if next_preset.is_some() || next_attention_color.is_some() {
        ThemeColors::resolve(resolved_preset, resolved_attention)
    } else {
        current_colors
    };
    if let Some(token_overrides) = overrides {
        next_colors = next_colors.with_overrides(token_overrides);
    }
    let settings_changed =
        current_preset != resolved_preset || current_attention_color != resolved_attention;
    let changed = settings_changed || current_colors != next_colors;
    changed.then_some(ResolvedThemeTransition {
        preset: resolved_preset,
        attention_color: resolved_attention,
        colors: next_colors,
        settings_changed,
    })
}

/// Returns `true` when `key` and `modifiers` match the `Cmd+Option+V` ambient sliver toggle shortcut.
/// Option+V produces `√` on macOS US layouts, so accept both `v` and `√`.
pub(super) fn resolve_ambient_toggle_shortcut(key: &str, modifiers: KeyModifiers) -> bool {
    modifiers.platform
        && modifiers.alt
        && !modifiers.control
        && !modifiers.shift
        && (key.eq_ignore_ascii_case("v") || key == "√")
}

impl CockpitShell {
    /// Unified live theme mutation shared by Settings, Command Palette, and `ControlCommand::SetTheme` (`RULE-027`).
    ///
    /// Updates `theme_preset`, `theme_colors` (applying `attention_color` and optional MCP token `overrides`),
    /// and `app_settings`, resets `shaped_row_cache`, persists `settings.json`, and notifies observers.
    /// Returns `true` when any theme state changed.
    pub(super) fn apply_theme_update(
        &mut self,
        next_preset: Option<ThemePreset>,
        next_attention_color: Option<Option<u32>>,
        overrides: Option<&ThemeOverrides>,
        cx: &mut Context<Self>,
    ) -> bool {
        if next_preset.is_none()
            && let Some(custom_id) = self.custom_palette_id.clone()
            && let Some(palette) = self.assets.palette(&custom_id)
        {
            let target_attention =
                next_attention_color.unwrap_or(self.app_settings.attention_color);
            let mut next_colors = palette.colors.with_attention_color(target_attention);
            if let Some(ov) = overrides {
                next_colors = next_colors.with_overrides(ov);
            }
            let attention_changed = target_attention != self.app_settings.attention_color;
            if !attention_changed && next_colors == self.theme_colors {
                return false;
            }
            self.app_settings.attention_color = target_attention;
            self.theme_colors = next_colors;
            self.buddies.sprites.set_theme(next_colors);
            self.ambient_sliver.set_theme(next_colors);
            self.center_webview.set_theme(next_colors);
            self.push_built_in_webview_snapshot_if_active(true);
            self.sync_terminal_vt_config();
            self.invalidate_all_pane_snapshots(cx);
            self.clear_all_shaped_row_caches(cx);
            self.notify_panels(PanelDirtyMask::AMBIENT, cx);
            self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
            if attention_changed {
                self.persist_settings_now();
            }
            cx.notify();
            return true;
        }
        let had_custom = self.custom_palette_id.is_some();
        if next_preset.is_some() {
            self.custom_palette_id = None;
        }
        let Some(transition) = resolve_next_theme_state(
            self.theme_preset,
            self.app_settings.attention_color,
            self.theme_colors,
            next_preset,
            next_attention_color,
            overrides,
        ) else {
            if had_custom && next_preset.is_some() {
                let mut next_colors =
                    ThemeColors::resolve(self.theme_preset, self.app_settings.attention_color);
                if let Some(ov) = overrides {
                    next_colors = next_colors.with_overrides(ov);
                }
                self.theme_colors = next_colors;
                self.buddies.sprites.set_theme(next_colors);
                self.ambient_sliver.set_theme(next_colors);
                self.center_webview.set_theme(next_colors);
                self.sync_terminal_vt_config();
                self.invalidate_all_pane_snapshots(cx);
                self.clear_all_shaped_row_caches(cx);
                self.notify_panels(PanelDirtyMask::AMBIENT, cx);
            self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
                self.persist_asset_selections_now();
                cx.notify();
                return true;
            }
            return false;
        };
        self.theme_preset = transition.preset;
        self.theme_colors = transition.colors;
        self.buddies.sprites.set_theme(transition.colors);
        self.ambient_sliver.set_theme(transition.colors);
        self.center_webview.set_theme(transition.colors);
        self.push_built_in_webview_snapshot_if_active(true);
        self.app_settings.theme_preset = transition.preset;
        self.app_settings.attention_color = transition.attention_color;
        self.sync_terminal_vt_config();
        self.invalidate_all_pane_snapshots(cx);
        self.clear_all_shaped_row_caches(cx);
        self.notify_panels(PanelDirtyMask::AMBIENT, cx);
        self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
        if transition.settings_changed {
            self.persist_settings_now();
        }
        if had_custom && next_preset.is_some() {
            self.persist_asset_selections_now();
        }
        cx.notify();
        true
    }

    /// Activates a saved custom color palette live across windows and persists `assets/selections.json`.
    pub(crate) fn set_custom_palette(&mut self, palette_id: &str, cx: &mut Context<Self>) {
        let Some(palette) = self.assets.palette(palette_id) else {
            return;
        };
        let next_colors = palette
            .colors
            .with_attention_color(self.app_settings.attention_color);
        if self.custom_palette_id.as_deref() == Some(palette_id) && self.theme_colors == next_colors
        {
            return;
        }
        self.custom_palette_id = Some(palette_id.to_string());
        self.theme_colors = next_colors;
        self.buddies.sprites.set_theme(next_colors);
        self.ambient_sliver.set_theme(next_colors);
        self.center_webview.set_theme(next_colors);
        self.push_built_in_webview_snapshot_if_active(true);
        self.sync_terminal_vt_config();
        self.invalidate_all_pane_snapshots(cx);
        self.clear_all_shaped_row_caches(cx);
        self.notify_panels(PanelDirtyMask::AMBIENT, cx);
        self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
        self.persist_asset_selections_now();
        cx.notify();
    }

    /// Atomically persists active custom palette, workspace Buddy, and local pack selections to `assets/selections.json`.
    pub(super) fn persist_asset_selections_now(&self) {
        let selections = ActiveAssetSelections {
            palette_id: self.custom_palette_id.clone(),
            workspace_buddy_id: self
                .buddies
                .controller
                .active_custom_buddy_id()
                .map(str::to_string),
            workspace_pack_id: self
                .buddies
                .controller
                .active_local_pack_id()
                .map(str::to_string),
        };
        match self.assets.selections_change(&selections) {
            Ok(change) => self.enqueue_asset_change(change),
            Err(err) => eprintln!("owo-mux failed to persist asset selections: {err}"),
        }
    }

    /// Hands an asset file write or removal to the coalescing E-core writer, keeping fsync off the UI thread.
    pub(super) fn enqueue_asset_change(&self, change: Option<AssetFileChange>) {
        match change {
            Some(AssetFileChange::Write { path, payload }) => {
                self.persistence_worker.enqueue(path, payload);
            }
            Some(change) => self.persistence_worker.enqueue_change(change),
            None => {}
        }
    }

    /// Switches the cockpit Theme Preset live across both windows and persists `settings.json` atomically.
    pub(crate) fn set_theme_preset(&mut self, preset: ThemePreset, cx: &mut Context<Self>) {
        self.apply_theme_update(Some(preset), None, None, cx);
    }

    /// Sets inline Sidebar Buddy sprite visibility live and persists the preference to `settings.json`.
    pub(crate) fn set_show_inline_buddies(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::BuddiesSliver)
            == visible
            && self.app_settings.show_inline_buddies == visible
        {
            return;
        }
        match self
            .runtime
            .set_panel_visible(PanelSlot::BuddiesSliver, visible)
        {
            Ok(_) => {
                self.last_error = None;
                self.app_settings.show_inline_buddies = visible;
                self.persist_settings_now();
                self.reschedule_deadline_timer(cx);
            }
            Err(err) => {
                self.set_last_error("cockpit.ambient_theme", err.to_string());
            }
        }
        cx.notify();
    }

    /// Updates the default Sidebar mode preference, applies its mode live, and persists `settings.json`.
    pub(crate) fn set_default_sidebar_mode(
        &mut self,
        mode: DefaultSidebarMode,
        cx: &mut Context<Self>,
    ) {
        let target_sidebar_mode = mode.to_sidebar_mode();
        if self.app_settings.default_sidebar_mode == mode
            && self.sidebar_mode == target_sidebar_mode
        {
            return;
        }
        if self.set_sidebar_mode(target_sidebar_mode, cx) {
            self.app_settings.default_sidebar_mode = mode;
            let _ = self.dismiss_all_terminal_context_menus(cx);
            self.persist_settings_now();
        }
        cx.notify();
    }

    /// Sets the global `dangerously_skip_permissions` preference and persists `settings.json` atomically.
    pub(crate) fn set_dangerously_skip_permissions(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if self.app_settings.dangerously_skip_permissions == enabled {
            return;
        }
        self.app_settings.dangerously_skip_permissions = enabled;
        self.persist_settings_now();
        cx.notify();
    }

    /// Sets the `confirm_close_session` preference and persists `settings.json` atomically.
    pub(crate) fn set_confirm_close_session(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.app_settings.confirm_close_session == enabled {
            return;
        }
        self.app_settings.confirm_close_session = enabled;
        self.persist_settings_now();
        cx.notify();
    }

    /// Synchronizes live preferences and enqueues `self.app_settings` (with only explicit user terminal
    /// overrides, never the in-memory Ghostty overlay) for atomic persistence to `settings.json` (`0o600`).
    pub(super) fn persist_settings_now(&mut self) {
        self.app_settings.icon_pack = self.buddies.controller.active_pack();
        self.app_settings.theme_preset = self.theme_preset;
        self.app_settings.show_inline_buddies = self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::BuddiesSliver);
        let Some(path) = self.settings_path.as_deref() else {
            return;
        };
        let mut persisted = self.app_settings.clone();
        // shortcut: settings.json v1 stores materialized TerminalSettings, so default-valued user overrides do not survive restart when Ghostty sets a different value; upgrade to a sparse override key set in schema v2.
        persisted.terminal = owo_mux_core::resolve_effective_terminal_settings(
            None,
            &self.ghostty_config.user_overrides,
        );
        persisted.terminal_font_size_px = persisted.terminal.font_size_px;
        let payload = serialize_app_settings(&persisted);
        self.persistence_worker.enqueue(path.to_path_buf(), payload);
    }

    /// Applies one non-echo `owo.toml`, `mux.toml`, or Ghostty config reload event on the UI thread.
    pub(super) fn apply_config_reload_event(
        &mut self,
        event: &ConfigReloadEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.sim_mode {
            return false;
        }
        let mut changed = false;
        if event.file == GHOSTTY_CONFIG_RELOAD_KEY {
            return self.reload_ghostty_config_overlay(cx);
        }
        if (event.file == OWO_SHARED_CONFIG_FILE_NAME || event.file == MUX_CONFIG_FILE_NAME)
            && let Some(config_dir) = default_owo_config_dir()
        {
            let (preset, err) = load_theme_preset_from_config_dir(&config_dir);
            if let Some(err) = err {
                eprintln!(
                    "owo-mux: config hot-reload theme parse warning ({}): {err}",
                    event.file
                );
            }
            if let Some(next_preset) = preset
                && next_preset != self.theme_preset
            {
                changed |= self.apply_theme_update(Some(next_preset), None, None, cx);
            }
            if event.file == OWO_SHARED_CONFIG_FILE_NAME {
                let (next_defaults, defaults_err) =
                    owo_mux_core::load_shared_defaults_config_from_config_dir(&config_dir);
                if let Some(err) = defaults_err {
                    eprintln!("owo-mux: config hot-reload [defaults] warning (owo.toml): {err}");
                } else if next_defaults != self.shared_defaults {
                    self.shared_defaults = next_defaults;
                    self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                    changed = true;
                }
            }
        }
        if event.file == MUX_CONFIG_FILE_NAME {
            self.reload_configured_apps(cx);
            match TerminalBridgeConfig::load_default() {
                Ok(bridge_cfg) if bridge_cfg.enabled != self.terminal_bridge.is_some() => {
                    self.terminal_bridge = TerminalBridgeController::start_if_enabled(bridge_cfg);
                    self.sync_terminal_bridge(self.elapsed_ms());
                    changed = true;
                }
                Ok(_) => {}
                Err(err) => {
                    eprintln!("owo-mux: config hot-reload terminal_bridge warning: {err}");
                }
            }
            if let Some(config_path) = self.host_config_path.clone() {
                match OwoMuxConfig::load_from_path(&config_path) {
                    Ok(parsed) => {
                        changed |= self.reconcile_remote_hosts_from_config(parsed.hosts, cx);
                    }
                    Err(err) => {
                        owo_mux_core::log_event(
                            owo_mux_core::LogLevel::Warn,
                            "config.reload",
                            None,
                            None,
                            &format!("config hot-reload hosts warning: {err}"),
                        );
                        eprintln!("owo-mux: config hot-reload hosts warning: {err}");
                    }
                }
            }
        }
        changed
    }

    /// Reloads the in-memory Ghostty config overlay and reapplies 5-layer precedence live without persisting it.
    pub(super) fn reload_ghostty_config_overlay(&mut self, cx: &mut Context<Self>) -> bool {
        let next_overlay =
            load_ghostty_overlay_from_candidates(&self.ghostty_config.candidate_paths);
        if next_overlay == self.ghostty_config.overlay {
            return false;
        }
        let before = self.app_settings.terminal.clone();
        self.ghostty_config.overlay = next_overlay;
        let effective = owo_mux_core::resolve_effective_terminal_settings(
            self.ghostty_config.overlay.as_ref(),
            &self.ghostty_config.user_overrides,
        );
        if effective == before {
            return false;
        }
        self.app_settings.terminal = effective;
        self.app_settings.terminal_font_size_px = self.app_settings.terminal.font_size_px;
        self.finish_terminal_settings_change_with_persist(&before, false, cx);
        true
    }

    /// Sets ambient bar visibility from Settings, control commands, or shortcuts, persisting `ambient.json` and updating the 24 FPS timer (`RULE-027`).
    pub(crate) fn set_ambient_visible(
        &mut self,
        visible: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        if self.ambient_sliver.is_visible() == visible {
            return Ok(());
        }
        self.ambient_sliver.set_visible(visible)?;
        self.persist_ambient_state_now();
        self.last_error = None;
        self.reschedule_deadline_timer(cx);
        self.push_ambient_webview_snapshot_if_active();
        cx.notify();
        Ok(())
    }

    /// Pushes a live snapshot to `owo-mux://ambient` if that built-in WebView Session is currently active.
    pub(super) fn push_ambient_webview_snapshot_if_active(&mut self) {
        if self.center_webview.active_view().built_in_surface() == Some(MuxBuiltInSurface::Ambient)
        {
            let _ = self.push_built_in_webview_snapshot_if_active(true);
        }
    }

    /// Stages deletion of custom ambient `ambient_id`, clearing any active preview/selection and refreshing `owo-mux://ambient`.
    pub(super) fn delete_custom_ambient_inner(
        &mut self,
        ambient_id: &str,
        cx: &mut Context<Self>,
    ) -> Result<(owo_mux_core::CustomAmbientSpec, bool), owo_mux_core::AssetError> {
        let (removed, change) = self.assets.stage_ambient_removal(ambient_id)?;
        self.enqueue_asset_change(change);
        let mut reset_to_builtin = false;
        let _ = self.ambient_sliver.clear_preview_if_custom(ambient_id);
        if self.ambient_sliver.custom_ambient_id() == Some(ambient_id) {
            self.ambient_sliver.clear_custom_ambient();
            self.persist_ambient_state_now();
            reset_to_builtin = true;
        }
        self.notify_panels(PanelDirtyMask::AMBIENT, cx);
        self.push_ambient_webview_snapshot_if_active();
        cx.notify();
        Ok((removed, reset_to_builtin))
    }

    /// Applies a non-persisted hover preview of built-in `preset` to the top Ambient bar without writing `ambient.json`.
    pub(crate) fn preview_ambient_preset(&mut self, preset: AmbientPreset, cx: &mut Context<Self>) {
        if self.ambient_sliver.set_preview_preset(preset) {
            self.notify_panels(PanelDirtyMask::AMBIENT, cx);
        }
    }

    /// Applies a non-persisted hover preview of custom ambient `ambient_id` to the top Ambient bar without writing `ambient.json`.
    pub(crate) fn preview_custom_ambient(&mut self, ambient_id: &str, cx: &mut Context<Self>) {
        let Some(spec) = self.assets.ambient(ambient_id).cloned() else {
            return;
        };
        if self
            .ambient_sliver
            .set_preview_custom_ambient(Arc::new(spec))
        {
            self.notify_panels(PanelDirtyMask::AMBIENT, cx);
        }
    }

    /// Switches the active ambient visualization preset, clears any hover preview, persists `ambient.json`, and notifies observers (`RULE-027`).
    pub(crate) fn set_ambient_preset(&mut self, preset: AmbientPreset, cx: &mut Context<Self>) {
        let changed = self.ambient_sliver.preset() != preset
            || self.ambient_sliver.custom_ambient_id().is_some();
        let had_preview = self.ambient_sliver.is_previewing();
        self.ambient_sliver.set_preset(preset);
        if changed {
            self.persist_ambient_state_now();
        }
        self.push_ambient_webview_snapshot_if_active();
        if changed || had_preview {
            cx.notify();
        }
    }

    /// Switches the active ambient bar to a saved custom procedural ambient and persists `ambient.json` (`RULE-027`).
    pub(crate) fn set_custom_ambient(&mut self, ambient_id: &str, cx: &mut Context<Self>) {
        let Some(spec) = self.assets.ambient(ambient_id).cloned() else {
            return;
        };
        self.ambient_sliver.set_custom_ambient(Arc::new(spec));
        self.persist_ambient_state_now();
        self.push_ambient_webview_snapshot_if_active();
        cx.notify();
    }

    /// Executes one validated [`AmbientWebViewAction`] received over the `owo-mux://ambient` JS bridge.
    pub(super) fn handle_ambient_webview_action(
        &mut self,
        action: AmbientWebViewAction,
        cx: &mut Context<Self>,
    ) -> bool {
        match action {
            AmbientWebViewAction::PreviewPreset { preset } => {
                self.preview_ambient_preset(preset, cx);
                false
            }
            AmbientWebViewAction::PreviewCustom { id } => {
                self.preview_custom_ambient(&id, cx);
                false
            }
            AmbientWebViewAction::ClearPreview => {
                if self.ambient_sliver.clear_preview() {
                    self.notify_panels(PanelDirtyMask::AMBIENT, cx);
                }
                false
            }
            AmbientWebViewAction::SelectPreset { preset } => {
                self.set_ambient_preset(preset, cx);
                true
            }
            AmbientWebViewAction::SelectCustom { id } => {
                if self.assets.ambient(&id).is_some() {
                    self.set_custom_ambient(&id, cx);
                } else {
                    self.set_last_error("cockpit.ambient_theme", format!("custom ambient `{id}` no longer exists"));
                    self.push_ambient_webview_snapshot_if_active();
                }
                true
            }
            AmbientWebViewAction::ToggleVisible => {
                let next_visible = !self.ambient_sliver.is_visible();
                if let Err(err) = self.set_ambient_visible(next_visible, cx) {
                    self.set_last_error("cockpit.ambient_theme", err.to_string());
                }
                true
            }
            AmbientWebViewAction::DeleteCustom { id } => {
                if let Err(err) = self.delete_custom_ambient_inner(&id, cx) {
                    self.set_last_error("cockpit.ambient_theme", err.to_string());
                    self.push_ambient_webview_snapshot_if_active();
                }
                true
            }
        }
    }

    /// Toggles the optional top-middle native ambient visualization bar (`Cmd+Shift+V`),
    /// retiring GPU frame textures when hidden, updating the 24 FPS deadline timer, and persisting visibility + preset.
    pub(crate) fn toggle_ambient_sliver(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next_visible = !self.ambient_sliver.is_visible();
        match self.set_ambient_visible(next_visible, cx) {
            Ok(()) => {
                self.dismiss_transient_overlays(cx);
                self.focus_center_terminal(window, cx);
            }
            Err(err) => {
                self.set_last_error("cockpit.ambient_theme", err.to_string());
                cx.notify();
            }
        }
    }

    /// Shared state transition opening or focusing the built-in `owo-mux://ambient` WebView Session (`RULE-027`).
    pub(super) fn open_ambient_picker_inner(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        self.clear_system_monitor_state();
        self.command_palette = None;
        self.dismiss_transient_overlays(cx);
        self.end_all_pane_interactions(cx);
        if self.right_drawer_resize.end_drag() {
            self.artifact_panel.invalidate_bounds();
        }
        self.open_built_in_webview_session(MuxBuiltInSurface::Ambient, window, cx)?;
        self.sync_modal_webview_occlusion();
        let _ = self.push_built_in_webview_snapshot_if_active(true);
        self.reschedule_deadline_timer(cx);
        Ok(())
    }

    /// Opens or focuses the built-in `owo-mux://ambient` WebView Session.
    pub(crate) fn open_ambient_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = self.open_ambient_picker_inner(Some(window), cx) {
            self.set_last_error("cockpit.ambient_theme", err.to_string());
        }
        cx.notify();
    }

    /// Shared state transition closing any open `owo-mux://ambient` built-in WebView Session (`RULE-027`).
    pub(super) fn close_ambient_picker_inner(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        if self.ambient_sliver.clear_preview() {
            self.notify_panels(PanelDirtyMask::AMBIENT, cx);
        }
        for id in
            built_in_surface_session_ids(self.runtime.controller(), MuxBuiltInSurface::Ambient)
        {
            self.close_session_inner(id, None, false, cx)?;
        }
        self.sync_modal_webview_occlusion();
        self.reschedule_deadline_timer(cx);
        Ok(())
    }

    /// Toggles the built-in `owo-mux://ambient` WebView Session open/focused or closed.
    pub(crate) fn toggle_ambient_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if is_built_in_surface_active(self.runtime.controller(), MuxBuiltInSurface::Ambient) {
            if let Err(err) = self.close_ambient_picker_inner(cx) {
                self.set_last_error("cockpit.ambient_theme", err.to_string());
            }
            self.focus_center_terminal(window, cx);
            cx.notify();
        } else {
            self.open_ambient_picker(window, cx);
        }
    }

    /// Cycles forward through the built-in ambient visualization presets and persists the selection.
    pub(crate) fn next_ambient_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.next_ambient_preset_inner(Some(window), cx);
    }

    /// Shared ambient preset cycler usable with or without a live GPUI `Window`.
    pub(super) fn next_ambient_preset_inner(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> AmbientPreset {
        let next = self.ambient_sliver.preset().next();
        self.set_ambient_preset(next, cx);
        self.sidebar_rename = None;
        self.sidebar_context_menu = None;
        if let Some(window) = window {
            self.focus_center_terminal(window, cx);
        }
        next
    }

    /// Serializes and enqueues the ambient sliver's visibility and chosen preset to `ambient.json` on the coalescing E-core writer.
    pub(super) fn persist_ambient_state_now(&self) {
        let Some(path) = self.ambient_state_path.as_deref() else {
            return;
        };
        let payload = serialize_ambient_state(&self.ambient_sliver.state());
        self.persistence_worker.enqueue(path.to_path_buf(), payload);
    }
}
