use super::*;

/// Minimum cooldown in milliseconds between background `OwO Speak.app` launch attempts.
pub(super) const OWO_SPEAK_LAUNCH_COOLDOWN_MS: u64 = 5_000;

/// Delay in milliseconds before re-polling `OwO Speak` `control.sock` after launching `OwO Speak.app`.
pub(super) const OWO_SPEAK_LAUNCH_REPOLL_DELAY_MS: u64 = 1_500;

/// macOS application bundle name passed to `/usr/bin/open -g -a`.
pub(super) const OWO_SPEAK_APP_NAME: &str = "OwO Speak";

/// Animation frame interval in milliseconds for the live Dictation waveform and `MM:SS.t` timer.
pub(super) const SPEAK_DICTATION_ANIM_FRAME_MS: u64 = 100;

/// Returns the next live Dictation animation deadline when dictation is active and the Dictation tab is visible.
pub(super) const fn speak_live_dictation_deadline_ms(
    is_live_dictating: bool,
    speak_tab_active: bool,
    now_ms: u64,
) -> Option<u64> {
    if is_live_dictating && speak_tab_active {
        Some(now_ms.saturating_add(SPEAK_DICTATION_ANIM_FRAME_MS))
    } else {
        None
    }
}

/// Applies a batch of metadata-only `speak.*` updates to `panel`, returning `(state_changed, needs_refresh)`.
pub(super) fn apply_speak_event_batch(
    panel: &mut TranscriptsPanelState,
    events: &[SpeakEventUpdate],
    now_ms: u64,
) -> (bool, bool) {
    let mut state_changed = false;
    let mut needs_refresh = false;
    for ev in events {
        state_changed |= panel.apply_speak_event(ev, now_ms);
        if matches!(
            ev.kind,
            SpeakEventKind::DictationCommitted | SpeakEventKind::Lagged
        ) {
            needs_refresh = true;
        }
    }
    (state_changed, needs_refresh)
}

/// Returns `true` and records `now_ms` when `OWO_SPEAK_LAUNCH_COOLDOWN_MS` has elapsed since the previous `OwO Speak` launch attempt.
pub(super) fn claim_speak_launch_cooldown(last_launch_ms: &mut Option<u64>, now_ms: u64) -> bool {
    if let Some(prev_ms) = *last_launch_ms
        && now_ms.saturating_sub(prev_ms) < OWO_SPEAK_LAUNCH_COOLDOWN_MS
    {
        return false;
    }
    *last_launch_ms = Some(now_ms);
    true
}

/// Builds the zero-shell `/usr/bin/open -g -a "OwO Speak"` command used to spin up `OwO Speak.app` in the background.
pub(super) fn build_launch_owo_speak_command() -> Command {
    let mut cmd = Command::new("/usr/bin/open");
    cmd.args(["-g", "-a", OWO_SPEAK_APP_NAME])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

/// Launches `OwO Speak.app` in the background via `/usr/bin/open -g -a "OwO Speak"` (zero shell).
pub(super) fn launch_owo_speak_app() -> Result<(), CoreError> {
    build_launch_owo_speak_command().spawn().map_err(|err| {
        CoreError::backend(
            "launch OwO Speak",
            format!("failed to launch {OWO_SPEAK_APP_NAME} via /usr/bin/open: {err}"),
        )
    })?;
    Ok(())
}

/// Exact `brew install` command pre-typed (never auto-executed) when `owo` is absent on surface focus.
pub(super) const OWO_CLI_BREW_INSTALL_COMMAND: &str = "brew install OwO-Workshop/tap/owo";

/// Builds the subprocess `Command` for an add-on lifecycle action, disabling Homebrew auto-updates and env hints for `brew`.
pub(super) fn build_addon_lifecycle_process(
    resolved_program: &Path,
    program_name: &str,
    args: &[&str],
) -> std::process::Command {
    let mut command = std::process::Command::new(resolved_program);
    command.args(args);
    if program_name == "brew"
        || resolved_program
            .file_name()
            .is_some_and(|name| name == "brew")
    {
        command
            .env("HOMEBREW_NO_AUTO_UPDATE", "1")
            .env("HOMEBREW_NO_ENV_HINTS", "1");
    }
    command
}

/// Searches `PATH` and standard macOS Homebrew binary prefixes for an executable named `program` (zero shell interpolation).
pub(super) fn resolve_executable_path(program: &str, fallback_dirs: &[&str]) -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(program);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    for dir in fallback_dirs {
        let candidate = Path::new(dir).join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Returns `true` when `path` is a regular file with at least one executable permission bit set.
pub(super) fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

impl CockpitShell {
    /// Returns `true` when the `OwO Speak` `Dictation` right-drawer tab is currently open and active.
    pub(super) fn is_speak_tab_active(&self) -> bool {
        self.active_context_override.is_none()
            && self.runtime.controller().active_right_drawer_tab()
                == Some(RightDrawerTab::Transcripts)
    }

    /// Drains live `owod` `speak.*` events onto the UI thread, syncing pill dictation state, waking waveform animation, and refreshing transcripts on commit.
    pub(super) fn drain_speak_events(&mut self, now_ms: u64, cx: &mut Context<Self>) -> bool {
        let mut events = Vec::new();
        if let Some(rx) = &self.speak_event_rx {
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
        }
        if events.is_empty() {
            return false;
        }
        let (state_changed, needs_refresh) =
            apply_speak_event_batch(&mut self.transcripts_panel, &events, now_ms);
        if needs_refresh && self.should_probe_speak_bridge() {
            self.refresh_speak_transcripts_inner(true, false, cx);
        }
        if state_changed {
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            self.reschedule_deadline_timer_if_sooner(cx);
        }
        state_changed
    }

    /// Passively checks whether `OwO Speak` is locally installed (zero network, zero socket connects).
    pub(super) fn probe_speak_installed_passive(&self) -> bool {
        let home = std::env::var("HOME").ok().map(PathBuf::from);
        let current_exe = std::env::current_exe().ok();
        detect_owo_speak_installed(
            home.as_deref(),
            current_exe.as_deref(),
            self.bridges_config.speak_socket_path.as_deref(),
        )
    }

    /// Passively checks whether the trusted `owo` CLI (`OwO Control`) is locally installed (zero network).
    pub(super) fn probe_control_installed_passive(&self) -> bool {
        resolve_owo_cli_binary().is_some()
    }

    /// Captures a metadata-only `SpeakStoreFingerprint` via `fs::symlink_metadata` (zero plaintext reads).
    pub(super) fn probe_speak_fingerprint_passive(&self) -> SpeakStoreFingerprint {
        let home = std::env::var("HOME").ok().map(PathBuf::from);
        probe_speak_store_fingerprint(
            home.as_deref(),
            self.bridges_config.speak_socket_path.as_deref(),
        )
    }

    /// Passively re-probes local install status for all four OwO sibling add-ons and reconciles Speak/Control state.
    pub(super) fn refresh_local_addon_statuses(&mut self, cx: &mut Context<Self>) {
        if self.sim_mode {
            return;
        }
        let home = std::env::var("HOME").ok().map(PathBuf::from);
        let current_exe = std::env::current_exe().ok();
        let prev_flags = self.addons_state.installed_flags;
        let prev_owo_cli = self.owo_cli_installed;
        self.owo_cli_installed = resolve_owo_cli_binary().is_some();
        self.addons_state.refresh_installed_statuses(
            home.as_deref(),
            current_exe.as_deref(),
            self.bridges_config.speak_socket_path.as_deref(),
        );
        self.speak_last_install_probe_ms = Some(self.elapsed_ms());
        let speak_now = self.addons_state.is_installed(OwOAddonId::Speak);
        self.reconcile_speak_installed(speak_now, cx);
        if self.addons_state.installed_flags != prev_flags || self.owo_cli_installed != prev_owo_cli
        {
            self.notify_panels(
                PanelDirtyMask::RIGHT_DRAWER.union(PanelDirtyMask::SIDEBAR),
                cx,
            );
        }
    }

    /// Applies an updated passive `speak_installed` detection result, clearing or warming the `OwO Speak` bridge cleanly.
    pub(super) fn reconcile_speak_installed(&mut self, installed: bool, cx: &mut Context<Self>) {
        self.addons_state
            .set_installed(OwOAddonId::Speak, installed);
        if self.speak_installed == installed {
            return;
        }
        let was_probing = self.should_probe_speak_bridge();
        self.speak_installed = installed;
        let now_probing = self.should_probe_speak_bridge();
        if was_probing && !now_probing {
            self.speak_fetch_task = None;
            self.speak_launch_repoll_task = None;
            self.speak_fetch_in_flight = false;
            self.speak_last_fingerprint = None;
            self.transcripts_panel.clear();
        } else if !was_probing && now_probing {
            self.refresh_speak_transcripts_inner(false, false, cx);
        }
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
    }

    /// Clears cached `OwO Speak` transcript/snippet state and switches off the `Dictation` tab if it was open.
    pub(super) fn clear_disabled_speak_tab_state(&mut self, cx: &mut Context<Self>) {
        self.speak_fetch_task = None;
        self.speak_launch_repoll_task = None;
        self.speak_fetch_in_flight = false;
        self.speak_last_fingerprint = None;
        self.transcripts_panel.clear();
        self.runtime.reset_last_right_drawer_tab_if_transcripts();
        if self.active_context_override.is_none()
            && self.runtime.controller().active_right_drawer_tab()
                == Some(RightDrawerTab::Transcripts)
        {
            if let Err(err) = self
                .runtime
                .select_right_drawer_tab(RightDrawerTab::Tickets)
            {
                self.set_last_error("cockpit.addons_speak", err.to_string());
            } else {
                self.sync_right_drawer_side_effects(cx);
            }
        }
    }

    /// Runs periodic passive install detection, metadata fingerprint change checks, and silent E-core refreshes.
    pub(super) fn tick_speak_live_refresh(&mut self, now_ms: u64, cx: &mut Context<Self>) {
        if self.transcripts_panel.is_live_dictating() && self.is_speak_tab_active() {
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        }
        if self.sim_mode {
            return;
        }
        let tab_active = self.is_speak_tab_active();
        if !tab_active
            && self
                .speak_last_install_probe_ms
                .is_none_or(|last| now_ms.saturating_sub(last) >= SPEAK_BG_PROBE_INTERVAL_MS)
        {
            self.speak_last_install_probe_ms = Some(now_ms);
            let speak_now = self.probe_speak_installed_passive();
            self.reconcile_speak_installed(speak_now, cx);
            let control_now = self.probe_control_installed_passive();
            if self.addons_state.is_installed(OwOAddonId::Control) != control_now
                || self.owo_cli_installed != control_now
            {
                self.owo_cli_installed = control_now;
                self.addons_state
                    .set_installed(OwOAddonId::Control, control_now);
                self.notify_panels(
                    PanelDirtyMask::RIGHT_DRAWER.union(PanelDirtyMask::SIDEBAR),
                    cx,
                );
            }
        }

        let probe_enabled = self.should_probe_speak_bridge();
        match evaluate_speak_refresh_tick(
            tab_active,
            probe_enabled,
            self.speak_fetch_in_flight,
            self.speak_last_fingerprint_check_ms,
            self.speak_last_full_poll_ms,
            now_ms,
        ) {
            SpeakRefreshDecision::None => {}
            SpeakRefreshDecision::CheckFingerprint => {
                self.speak_last_fingerprint_check_ms = Some(now_ms);
                let next_fp = self.probe_speak_fingerprint_passive();
                if self.speak_last_fingerprint != Some(next_fp) {
                    self.speak_last_fingerprint = Some(next_fp);
                    self.refresh_speak_transcripts_inner(false, false, cx);
                }
            }
            SpeakRefreshDecision::FullRefresh => {
                self.speak_last_fingerprint_check_ms = Some(now_ms);
                self.speak_last_fingerprint = Some(self.probe_speak_fingerprint_passive());
                self.refresh_speak_transcripts_inner(false, false, cx);
            }
        }
    }

    /// Returns `true` when the `Dictation` Context Tile is visible (`Auto` and `Always` show it; only `Hidden` hides it).
    pub(super) const fn effective_speak_transcripts_enabled(&self) -> bool {
        resolve_speak_tab_enabled(
            self.app_settings.speak_tab_mode,
            self.bridges_config.speak_tab_mode,
            self.speak_installed,
        )
    }

    /// Returns `true` strictly when `Dictation` is visible AND `OwO Speak` is locally installed (zero IPC when absent).
    pub(super) const fn should_probe_speak_bridge(&self) -> bool {
        should_probe_speak_bridge(
            self.effective_speak_transcripts_enabled(),
            self.speak_installed,
        )
    }

    /// Sets the persisted `OwO Speak` `Dictation` tile visibility mode (`Auto`, `Always`, or `Hidden`).
    pub(crate) fn set_speak_tab_mode(
        &mut self,
        mode: SpeakTabMode,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.app_settings.speak_tab_mode = mode;
        self.app_settings.speak_transcripts_tab = matches!(mode, SpeakTabMode::Always);
        if mode != SpeakTabMode::Hidden && !self.sim_mode {
            let installed = self.probe_speak_installed_passive();
            self.speak_installed = installed;
            self.addons_state
                .set_installed(OwOAddonId::Speak, installed);
            self.speak_last_install_probe_ms = Some(self.elapsed_ms());
        }
        let now_visible = self.effective_speak_transcripts_enabled();
        if !now_visible {
            self.clear_disabled_speak_tab_state(cx);
            if let Some(main_window) = window {
                self.focus_center_terminal(main_window, cx);
            }
        } else if mode == SpeakTabMode::Always {
            self.active_context_override = None;
            self.pending_terminal_focus = true;
            match self
                .runtime
                .select_right_drawer_tab(RightDrawerTab::Transcripts)
            {
                Ok(()) => {
                    self.last_error = None;
                    self.sync_right_drawer_side_effects(cx);
                    if self.should_probe_speak_bridge() {
                        self.refresh_speak_transcripts_inner(true, true, cx);
                    }
                    if let Some(main_window) = window {
                        self.focus_center_terminal(main_window, cx);
                    }
                }
                Err(err) => {
                    self.set_last_error("cockpit.addons_speak", err.to_string());
                }
            }
        } else if self.should_probe_speak_bridge() {
            self.refresh_speak_transcripts_inner(false, false, cx);
        }
        self.persist_settings_now();
        self.sync_modal_webview_occlusion();
        self.reschedule_deadline_timer_if_sooner(cx);
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        cx.notify();
    }

    /// Hides the Context Tile for `addon` (`Speak` or `Control`), persists `settings.json`, and switches back to `Tickets`.
    pub(crate) fn disable_context_tile(
        &mut self,
        addon: OwOAddonId,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        match addon {
            OwOAddonId::Speak => {
                self.set_speak_tab_mode(SpeakTabMode::Hidden, window, cx);
            }
            OwOAddonId::Control => {
                self.app_settings.control_tile_hidden = true;
                if let Some(main_window) = window {
                    self.focus_center_terminal(main_window, cx);
                }
                self.persist_settings_now();
                self.sync_modal_webview_occlusion();
                self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                cx.notify();
            }
            OwOAddonId::Hardware | OwOAddonId::Harness => {}
        }
    }

    /// Re-enables a previously hidden Context Tile (`Speak` or `Control`) and persists `settings.json`.
    pub(crate) fn enable_context_tile(&mut self, addon: OwOAddonId, cx: &mut Context<Self>) {
        match addon {
            OwOAddonId::Speak => {
                self.bridges_config.speak_tab_mode = SpeakTabMode::Auto;
                self.set_speak_tab_mode(SpeakTabMode::Auto, None, cx);
            }
            OwOAddonId::Control => {
                self.app_settings.control_tile_hidden = false;
                self.persist_settings_now();
                self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                cx.notify();
            }
            OwOAddonId::Hardware | OwOAddonId::Harness => {}
        }
    }

    /// Toggles the inline `Learn more` detail disclosure for `addon` (zero popup modals).
    pub(crate) fn toggle_addon_learn_more(&mut self, addon: OwOAddonId, cx: &mut Context<Self>) {
        self.addons_state.toggle_learn_more(addon);
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        cx.notify();
    }

    /// Opens `OwO Control` (`owo ui config`) as a zero-network `owo-ui://config/` Mux webview session.
    pub(crate) fn open_owo_control_webview(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.addons_state.set_last_error(OwOAddonId::Control, None);
        let target = OwOUiWebViewTarget {
            surface: OwOUiSurface::Config,
            path: None,
        };
        if let Err(err) = self.open_ui_webview_session(target, window, cx) {
            let msg = format!("failed to open OwO Control (`owo ui config`): {err}");
            self.addons_state
                .set_last_error(OwOAddonId::Control, Some(msg.clone()));
            self.push_toast(ToastRequest::new(ToastKind::Error, msg), cx);
        }
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        cx.notify();
    }

    /// Executes automatic background `Install` or `Uninstall` for `addon` on Apple Silicon E-cores (`ThreadQosClass::Utility`)
    /// using strictly explicit static argv (`owo` CLI when present, else `brew`, NEVER `sh -c`).
    pub(crate) fn run_addon_lifecycle_action(
        &mut self,
        addon: OwOAddonId,
        action: AddonLifecycleAction,
        cx: &mut Context<Self>,
    ) {
        if self.addons_state.busy_action(addon).is_some() {
            return;
        }
        if self.sim_mode {
            return;
        }
        self.addons_state.set_busy(addon, Some(action));
        self.addons_state.set_last_error(addon, None);
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        cx.notify();

        let slot_idx = match addon {
            OwOAddonId::Speak => 0,
            OwOAddonId::Control => 1,
            OwOAddonId::Hardware => 2,
            OwOAddonId::Harness => 3,
        };
        let task = cx.spawn(async move |this, cx| {
            let outcome = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                let homebrew_dirs = ["/opt/homebrew/bin", "/usr/local/bin"];
                let owo_bin = resolve_owo_cli_binary();
                let cmd = resolve_addon_lifecycle_command(addon, action, owo_bin.is_some());
                let resolved_program = if cmd.program == "owo" {
                    match owo_bin {
                        Some(path) => path,
                        None => {
                            return Err("Trusted `owo` CLI binary not found.".to_string());
                        }
                    }
                } else {
                    match resolve_executable_path(cmd.program, &homebrew_dirs) {
                        Some(path) => path,
                        None => {
                            return Err(
                                "Homebrew (`brew`) not found. Install Homebrew or open Learn more for offline install."
                                    .to_string(),
                            );
                        }
                    }
                };
                let output = build_addon_lifecycle_process(&resolved_program, cmd.program, cmd.args)
                    .output()
                    .map_err(|err| format!("failed to run `{}`: {err}", cmd.program))?;
                if output.status.success() {
                    Ok(())
                } else {
                    let fallback = format!(
                        "`{}` exited with status {}",
                        cmd.program,
                        output
                            .status
                            .code()
                            .map_or_else(|| "signal".to_string(), |code| code.to_string())
                    );
                    Err(sanitize_lifecycle_error_output(
                        &output.stderr,
                        &output.stdout,
                        &fallback,
                    ))
                }
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                shell.addons_state.set_busy(addon, None);
                shell.addon_lifecycle_tasks[slot_idx] = None;
                shell.refresh_local_addon_statuses(cx);
                match outcome {
                    Ok(()) => {
                        shell.addons_state.set_last_error(addon, None);
                        if addon == OwOAddonId::Speak {
                            match action {
                                AddonLifecycleAction::Install => {
                                    if shell.should_probe_speak_bridge() {
                                        shell.refresh_speak_transcripts_inner(true, false, cx);
                                    }
                                }
                                AddonLifecycleAction::Uninstall => {
                                    shell.speak_fetch_task = None;
                                    shell.speak_fetch_in_flight = false;
                                    shell.speak_last_fingerprint = None;
                                    shell.transcripts_panel.clear();
                                }
                            }
                        }
                        shell.push_toast(
                            ToastRequest::new(
                                ToastKind::Success,
                                format!("{} {}", action.completed_verb(), addon.display_name()),
                            ),
                            cx,
                        );
                    }
                    Err(err_msg) => {
                        shell
                            .addons_state
                            .set_last_error(addon, Some(err_msg.clone()));
                        let verb = match action {
                            AddonLifecycleAction::Install => "install",
                            AddonLifecycleAction::Uninstall => "uninstall",
                        };
                        shell.push_toast(
                            ToastRequest::new(
                                ToastKind::Error,
                                format!("Failed to {verb} {}: {err_msg}", addon.display_name()),
                            ),
                            cx,
                        );
                    }
                }
                shell.reschedule_deadline_timer_if_sooner(cx);
                shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                cx.notify();
            });
        });
        self.addon_lifecycle_tasks[slot_idx] = Some(task);
    }

    /// Builds a hardened `UnixSpeakBridgeClient` resolved from `$HOME` and `[bridges] speak_socket_path`.
    pub(super) fn build_speak_client(&self) -> Option<UnixSpeakBridgeClient> {
        let home = std::env::var("HOME").ok()?;
        if home.trim().is_empty() {
            return None;
        }
        Some(UnixSpeakBridgeClient::from_home(
            Path::new(&home),
            self.bridges_config.speak_socket_path.as_deref(),
        ))
    }

    /// Launches `OwO Speak.app` in the background (with a 5 s cooldown) and schedules a 1.5 s follow-up `control.sock` poll.
    pub(crate) fn launch_owo_speak_and_repoll(&mut self, cx: &mut Context<Self>) -> bool {
        if self.sim_mode || !self.speak_installed {
            return false;
        }
        let now_ms = self.elapsed_ms();
        if !claim_speak_launch_cooldown(&mut self.speak_last_launch_ms, now_ms) {
            return false;
        }
        if let Err(err) = launch_owo_speak_app() {
            self.transcripts_panel.unavailable_message = Some(err.to_string());
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            return false;
        }
        self.transcripts_panel.unavailable_message =
            Some("Launching OwO Speak… waiting for control.sock.".to_string());
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        self.speak_launch_repoll_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(OWO_SPEAK_LAUNCH_REPOLL_DELAY_MS))
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.speak_launch_repoll_task = None;
                if shell.should_probe_speak_bridge() {
                    shell.refresh_speak_transcripts_inner(true, false, cx);
                }
            });
        }));
        true
    }

    /// Triggers an explicit `OwO Speak` transcript and snippet refresh over `control.sock`.
    pub(crate) fn refresh_speak_transcripts(&mut self, cx: &mut Context<Self>) {
        self.refresh_speak_transcripts_inner(true, true, cx);
    }

    /// Runs an explicit or silent flicker-free E-core `OwO Speak` refresh over `0600` `control.sock`.
    pub(super) fn refresh_speak_transcripts_inner(
        &mut self,
        explicit: bool,
        force_refresh_detail: bool,
        cx: &mut Context<Self>,
    ) {
        if self.sim_mode {
            return;
        }
        if !self.should_probe_speak_bridge() {
            self.transcripts_panel.clear();
            self.speak_fetch_task = None;
            self.speak_fetch_in_flight = false;
            return;
        }
        if !explicit && self.speak_fetch_in_flight {
            return;
        }
        let now_ms = self.elapsed_ms();
        self.speak_last_full_poll_ms = Some(now_ms);
        self.speak_last_fingerprint_check_ms = Some(now_ms);
        self.speak_last_fingerprint = Some(self.probe_speak_fingerprint_passive());

        let Some(client) = self.build_speak_client() else {
            self.transcripts_panel.loading = false;
            self.transcripts_panel.status = None;
            self.transcripts_panel.unavailable_message =
                Some("HOME directory unavailable for OwO Speak control.sock".to_string());
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            return;
        };
        let had_data = self.transcripts_panel.has_loaded_data();
        let open_detail_key = self
            .transcripts_panel
            .selected_detail
            .as_ref()
            .map(|detail| (detail.id.clone(), detail.updated_at_unix_ms));

        self.transcripts_panel.generation = self.transcripts_panel.generation.wrapping_add(1);
        let generation = self.transcripts_panel.generation;
        self.speak_fetch_in_flight = true;
        if !had_data {
            self.transcripts_panel.loading = true;
            self.transcripts_panel.security_error = None;
            self.transcripts_panel.unavailable_message = None;
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        }

        self.speak_fetch_task = Some(cx.spawn(async move |this, cx| {
            let outcome = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                let status = client.fetch_status()?;
                let page = client.list_transcripts(0, DEFAULT_SPEAK_LIST_LIMIT)?;
                let snippets = client.list_snippets().unwrap_or_default();
                let refreshed_detail = if let Some((open_id, prev_updated_ms)) = open_detail_key {
                    let summary_changed = page
                        .transcripts
                        .iter()
                        .find(|item| item.id == open_id)
                        .is_some_and(|item| item.updated_at_unix_ms != prev_updated_ms);
                    let status_newer = status
                        .latest_updated_at_unix_ms
                        .is_some_and(|latest| latest > prev_updated_ms);
                    if force_refresh_detail || summary_changed || status_newer {
                        client.get_transcript(&open_id).ok()
                    } else {
                        None
                    }
                } else {
                    None
                };
                Ok::<_, SpeakBridgeError>((status, page, snippets, refreshed_detail))
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                if shell.transcripts_panel.generation != generation {
                    return;
                }
                shell.speak_fetch_in_flight = false;
                if !shell.should_probe_speak_bridge() {
                    return;
                }
                shell.transcripts_panel.loading = false;
                match outcome {
                    Ok((status, page, snippets, refreshed_detail)) => {
                        shell.transcripts_panel.status = Some(status);
                        shell.transcripts_panel.transcripts = page.transcripts;
                        shell.transcripts_panel.snippets = snippets;
                        if let Some(updated_detail) = refreshed_detail
                            && shell
                                .transcripts_panel
                                .selected_detail
                                .as_ref()
                                .is_some_and(|cur| cur.id == updated_detail.id)
                        {
                            shell.transcripts_panel.selected_detail = Some(updated_detail);
                        }
                        shell.transcripts_panel.unavailable_message = None;
                        shell.transcripts_panel.security_error = None;
                    }
                    Err(SpeakBridgeError::Unavailable(msg)) => {
                        shell.transcripts_panel.status = None;
                        shell.transcripts_panel.transcripts.clear();
                        shell.transcripts_panel.snippets.clear();
                        shell.transcripts_panel.selected_detail = None;
                        shell.transcripts_panel.unavailable_message = Some(msg);
                        shell.transcripts_panel.security_error = None;
                    }
                    Err(SpeakBridgeError::SecurityViolation(msg)) => {
                        shell.transcripts_panel.status = None;
                        shell.transcripts_panel.transcripts.clear();
                        shell.transcripts_panel.snippets.clear();
                        shell.transcripts_panel.selected_detail = None;
                        shell.transcripts_panel.security_error = Some(msg);
                    }
                    Err(err) => {
                        shell.transcripts_panel.status = None;
                        shell.transcripts_panel.selected_detail = None;
                        shell.transcripts_panel.unavailable_message = Some(err.to_string());
                    }
                }
                shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                shell.reschedule_deadline_timer_if_sooner(cx);
            });
        }));
    }

    /// Fetches a single decrypted `OwO Speak` transcript over `control.sock` on Apple Silicon E-cores.
    pub(crate) fn open_speak_transcript(&mut self, id: String, cx: &mut Context<Self>) {
        if self.sim_mode || !self.should_probe_speak_bridge() {
            return;
        }
        let Some(client) = self.build_speak_client() else {
            return;
        };
        self.transcripts_panel.generation = self.transcripts_panel.generation.wrapping_add(1);
        let generation = self.transcripts_panel.generation;
        self.speak_fetch_in_flight = true;
        self.transcripts_panel.loading = true;
        self.transcripts_panel.unavailable_message = None;
        self.transcripts_panel.security_error = None;
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);

        self.speak_fetch_task = Some(cx.spawn(async move |this, cx| {
            let outcome =
                spawn_on_qos_queue(ThreadQosClass::Utility, move || client.get_transcript(&id))
                    .await;

            let _ = this.update(cx, |shell, cx| {
                if shell.transcripts_panel.generation != generation {
                    return;
                }
                shell.speak_fetch_in_flight = false;
                if !shell.should_probe_speak_bridge() {
                    return;
                }
                shell.transcripts_panel.loading = false;
                match outcome {
                    Ok(detail) => {
                        shell.transcripts_panel.selected_detail = Some(detail);
                        shell.transcripts_panel.security_error = None;
                        shell.transcripts_panel.unavailable_message = None;
                    }
                    Err(SpeakBridgeError::Unavailable(msg)) => {
                        shell.transcripts_panel.status = None;
                        shell.transcripts_panel.transcripts.clear();
                        shell.transcripts_panel.snippets.clear();
                        shell.transcripts_panel.selected_detail = None;
                        shell.transcripts_panel.unavailable_message = Some(msg);
                        shell.transcripts_panel.security_error = None;
                    }
                    Err(SpeakBridgeError::SecurityViolation(msg)) => {
                        shell.transcripts_panel.status = None;
                        shell.transcripts_panel.transcripts.clear();
                        shell.transcripts_panel.snippets.clear();
                        shell.transcripts_panel.selected_detail = None;
                        shell.transcripts_panel.security_error = Some(msg);
                    }
                    Err(err) => {
                        shell.transcripts_panel.selected_detail = None;
                        shell.transcripts_panel.unavailable_message = Some(err.to_string());
                    }
                }
                shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            });
        }));
    }

    /// Switches the active filter tab inside the `Dictation` drawer (`Dictation`, `Meetings`, `Snippets`).
    pub(crate) fn select_speak_filter_tab(&mut self, tab: SpeakFilterTab, cx: &mut Context<Self>) {
        self.transcripts_panel.set_filter_tab(tab);
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
    }

    /// Handles a `⌘O` double-tap (`⌘O ×2`) or Dictate button click: opens the Dictation drawer on the `Dictation`
    /// sub-view and arms or stops live voice dictation without stealing focus from the active terminal.
    pub(crate) fn trigger_cmd_o_dictation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_context_override = None;
        self.transcripts_panel.set_filter_tab(SpeakFilterTab::Dictation);
        if let Err(err) = self
            .runtime
            .select_right_drawer_tab(RightDrawerTab::Transcripts)
        {
            self.set_last_error("cockpit.addons_speak", err.to_string());
        } else {
            self.last_error = None;
        }
        let now_ms = self.elapsed_ms();
        let now_listening = self.transcripts_panel.toggle_listening(now_ms);
        if now_listening {
            if self.should_probe_speak_bridge() {
                self.refresh_speak_transcripts_inner(true, false, cx);
            }
            self.push_toast(
                ToastRequest::new(ToastKind::Info, "Dictation listening · ⌘O ×2 to stop & insert"),
                cx,
            );
        } else if let Some(draft) = self.transcripts_panel.live_preview.take() {
            self.insert_speak_text_into_active_terminal(
                draft,
                "Inserted dictation into terminal",
                cx,
            );
        } else {
            self.push_toast(ToastRequest::new(ToastKind::Info, "Dictation stopped"), cx);
        }
        self.sync_right_drawer_side_effects(cx);
        self.sync_modal_webview_occlusion();
        self.reschedule_deadline_timer_if_sooner(cx);
        self.focus_center_terminal(window, cx);
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        cx.notify();
    }

    /// Stops active `⌘O ×2` listening and inserts any captured live preview directly into the focused terminal.
    pub(crate) fn stop_cmd_o_dictation_and_insert(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = self.transcripts_panel.stop_listening();
        if let Some(text) = draft {
            self.insert_speak_text_into_active_terminal(
                text,
                "Inserted dictation into terminal",
                cx,
            );
        } else {
            self.push_toast(ToastRequest::new(ToastKind::Info, "Dictation stopped"), cx);
        }
        self.focus_center_terminal(window, cx);
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        cx.notify();
    }

    /// Closes the open transcript detail viewer, cancels any in-flight detail fetch, and returns to the list.
    pub(crate) fn close_speak_transcript_detail(&mut self, cx: &mut Context<Self>) {
        self.transcripts_panel.generation = self.transcripts_panel.generation.wrapping_add(1);
        self.speak_fetch_task = None;
        self.speak_fetch_in_flight = false;
        self.transcripts_panel.loading = false;
        self.transcripts_panel.close_detail();
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
    }

    /// Copies read-only `OwO Speak` text (transcript or Sentinel Snippet) to the macOS clipboard with toast feedback.
    pub(crate) fn copy_speak_text(
        &mut self,
        text: String,
        toast_title: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.clipboard_writer.write(text);
        self.push_toast(ToastRequest::new(ToastKind::Success, toast_title), cx);
        cx.notify();
    }

    /// Pre-types sanitized `OwO Speak` text into the currently focused terminal via `execute_send_keys` with `enter: false` (never auto-executing).
    pub(crate) fn insert_speak_text_into_active_terminal(
        &mut self,
        text: String,
        toast_title: &'static str,
        cx: &mut Context<Self>,
    ) {
        let sanitized = sanitize_speak_terminal_insert_text(&text);
        if sanitized.is_empty() {
            self.push_toast(
                ToastRequest::new(ToastKind::Info, "Nothing to insert into terminal"),
                cx,
            );
            cx.notify();
            return;
        }
        let target_role = self.focused_terminal_role(cx);
        let target_session = self.pane_session_id(target_role);
        match execute_send_keys(&mut self.runtime, target_session, sanitized, &[], false, true) {
            Ok(_) => {
                self.mark_pane_snapshot_dirty(target_role, cx);
                self.push_toast(ToastRequest::new(ToastKind::Success, toast_title), cx);
            }
            Err(err) => {
                self.push_toast(
                    ToastRequest::new(
                        ToastKind::Error,
                        format!("Could not insert into terminal: {err}"),
                    ),
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// Selects a Context Drawer plugin tile (`Tickets`, `Artifacts`, `Dictation`, `Control`, or a registered `Wasm` plugin),
    /// ensuring the Context Drawer is open and synchronizing drawer side effects cleanly.
    pub(crate) fn select_context_plugin(
        &mut self,
        plugin: ContextPluginId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match plugin {
            ContextPluginId::Tickets => {
                self.select_right_drawer_tab(RightDrawerTab::Tickets, window, cx);
            }
            ContextPluginId::Artifacts => {
                self.select_right_drawer_tab(RightDrawerTab::Artifact, window, cx);
            }
            ContextPluginId::Dictation => {
                self.select_right_drawer_tab(RightDrawerTab::Transcripts, window, cx);
            }
            ContextPluginId::Helper => {
                self.active_context_override = Some(ContextPluginId::Helper);
                if self
                    .runtime
                    .controller()
                    .active_right_drawer_tab()
                    .is_none()
                    && let Err(err) = self
                        .runtime
                        .select_right_drawer_tab(RightDrawerTab::Tickets)
                {
                    self.set_last_error("cockpit.addons_speak", err.to_string());
                    cx.notify();
                    return;
                }
                self.last_error = None;
                self.sync_right_drawer_side_effects(cx);
                self.sync_modal_webview_occlusion();
                let _ = self.ensure_docked_helper_session(window, cx);
            }
            ContextPluginId::Wasm(panel_id) => {
                if !self.registered_wasm_panels.contains_key(&panel_id) {
                    return;
                }
                self.active_context_override = Some(ContextPluginId::Wasm(panel_id));
                if self
                    .runtime
                    .controller()
                    .active_right_drawer_tab()
                    .is_none()
                    && let Err(err) = self
                        .runtime
                        .select_right_drawer_tab(RightDrawerTab::Artifact)
                {
                    self.set_last_error("cockpit.addons_speak", err.to_string());
                    cx.notify();
                    return;
                }
                self.last_error = None;
                self.sync_right_drawer_side_effects(cx);
                self.sync_modal_webview_occlusion();
                self.focus_center_terminal(window, cx);
                cx.notify();
            }
        }
    }
}
