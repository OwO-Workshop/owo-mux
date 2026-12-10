use super::*;

/// Battery lid-close sleep override owned by `CockpitShell` (`#351`); `marker == None` keeps it inert (sim, no `$HOME`).
#[derive(Default)]
pub(super) struct LidSleepWiring {
    pub(super) state: LidSleepState,
    pub(super) marker: Option<PathBuf>,
    pub(super) battery_percent: Option<u8>,
    pub(super) approval_toast: Option<ToastId>,
    pub(super) battery_poll_task: Option<Task<()>>,
    /// When OwO last removed the marker; the old watchdog may still show `SleepDisabled=1` for a moment.
    pub(super) released_at: Option<Instant>,
}

/// How often the battery level is re-read while OwO holds `disablesleep 1`, for the 20% safety valve.
pub(super) const LID_SLEEP_BATTERY_POLL_INTERVAL: Duration = Duration::from_secs(60);

impl CockpitShell {
    /// Starts or tears down `MacOsPowerEnvironmentObserver` to match `keep_alive.is_enabled()`,
    /// logging and activating a slow fallback poll interval only if OS registration fails (`RULE-025`).
    pub(super) fn sync_keep_alive_power_observer(&mut self) {
        if self.sim_mode {
            return;
        }
        if self.keep_alive.is_enabled() {
            if self.power_env_observer.is_none() {
                match MacOsPowerEnvironmentObserver::register(self.power_env_wakeup_signal.clone())
                {
                    Ok(observer) => {
                        self.power_env_observer = Some(observer);
                        self.power_probe_fallback_next_ms = None;
                    }
                    Err(err) => {
                        eprintln!(
                            "owo-mux failed to register event-driven macOS power/display observer ({err}); falling back to {} ms polling",
                            POWER_ENV_FALLBACK_POLL_INTERVAL_MS
                        );
                        self.power_probe_fallback_next_ms = Some(
                            self.elapsed_ms()
                                .saturating_add(POWER_ENV_FALLBACK_POLL_INTERVAL_MS),
                        );
                    }
                }
            }
        } else {
            self.power_env_observer = None;
            self.power_probe_fallback_next_ms = None;
            self.power_probe_requeue = false;
        }
    }

    /// Explicitly releases the macOS Keep Alive IOKit assertion and unregisters power/display notifications before app exit (`RULE-025`).
    /// A failed lid-sleep marker release only logs: the watchdog still restores sleep once this pid exits.
    pub(crate) fn shutdown_keep_alive(&mut self) {
        self.power_env_observer = None;
        self.power_probe_fallback_next_ms = None;
        self.power_probe_requeue = false;
        if self.lid_sleep.state == LidSleepState::Engaged
            && let Err(err) = self.release_lid_sleep_marker()
        {
            eprintln!("owo-mux failed to release lid sleep override on quit: {err}");
        }
        if let Err(err) = self.keep_alive.disable() {
            eprintln!("owo-mux failed to release Keep Alive assertion on quit: {err}");
        }
    }

    /// Restores a `disablesleep` marker that a crash or reboot left behind, off the UI thread (`#351`).
    /// Parks the state at `Engaging` during the removal, so a fresh engage can't race it.
    pub(super) fn recover_stale_lid_sleep_marker(&mut self, cx: &mut Context<Self>) {
        let Some(marker) = self.lid_sleep.marker.clone() else {
            return;
        };
        if !marker.exists() {
            return;
        }
        self.lid_sleep.state = LidSleepState::Engaging;
        cx.spawn(async move |this, cx| {
            let outcome = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                recover_stale_lid_sleep_marker(&mut LiveSleepOverride, &marker)
            })
            .await;
            let _ = this.update(cx, |shell, cx| {
                shell.lid_sleep.state = LidSleepState::Off;
                if let Err(err) = outcome {
                    shell.warn_lid_sleep(
                        "Lid sleep may still be off from the last run",
                        format!("Run `sudo pmset -a disablesleep 0` to restore it: {err}"),
                        cx,
                    );
                }
                shell.reconcile_lid_sleep_override(cx);
            });
        })
        .detach();
    }

    /// Drives the battery lid-sleep override from Keep Alive, power source, live local Sessions and battery level (`#351`).
    pub(super) fn reconcile_lid_sleep_override(&mut self, cx: &mut Context<Self>) {
        if self.lid_sleep.marker.is_none() {
            return;
        }
        let source = self.keep_alive.environment().source;
        if source != PowerSource::Battery {
            self.lid_sleep.battery_percent = None;
        }
        let controller = self.runtime.controller();
        let inputs = LidSleepInputs {
            keep_alive_enabled: self.keep_alive.is_enabled(),
            source,
            live_local_sessions: count_live_local_sessions(
                controller.hosts(),
                controller.sessions(),
            ),
            battery_percent: self.lid_sleep.battery_percent,
        };
        if self.lid_sleep.state == LidSleepState::AwaitingApproval
            && let Some(id) = self.lid_sleep.approval_toast
            && !self.toasts.toasts().iter().any(|toast| toast.id == id)
        {
            self.lid_sleep.approval_toast = None;
            self.lid_sleep.state = LidSleepState::Declined;
            self.warn_lid_sleep(
                "The lid will sleep on battery",
                "The Keep Alive lid-sleep approval was dismissed. Toggle Keep Alive to be asked again."
                    .to_string(),
                cx,
            );
        }
        let (next, action) = reconcile_lid_sleep(self.lid_sleep.state, inputs);
        self.lid_sleep.state = next;
        match action {
            LidSleepAction::None => {}
            LidSleepAction::RequestApproval => self.request_lid_sleep_approval(cx),
            LidSleepAction::WithdrawApproval => {
                if let Some(id) = self.lid_sleep.approval_toast.take()
                    && self.toasts.dismiss(id)
                {
                    cx.notify();
                }
            }
            LidSleepAction::Release => {
                if let Err(err) = self.release_lid_sleep_marker() {
                    self.warn_lid_sleep("Lid sleep stays off until OwO quits", err.to_string(), cx);
                }
                cx.notify();
            }
        }
    }

    /// Reads `SleepDisabled` and the battery level off-thread, then shows the Micro-Approval toast unless it isn't needed.
    /// Waits out our old watchdog's grace first: `SleepDisabled` read before it restores sleep would look like a pre-existing setting.
    pub(super) fn request_lid_sleep_approval(&mut self, cx: &mut Context<Self>) {
        let settle = self
            .lid_sleep
            .released_at
            .map(|at| LID_SLEEP_WATCHDOG_GRACE.saturating_sub(at.elapsed()))
            .unwrap_or_default();
        cx.spawn(async move |this, cx| {
            let probe = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                std::thread::sleep(settle);
                let port = LiveSleepOverride;
                (port.sleep_disabled(), port.battery_percent())
            })
            .await;
            let _ = this.update(cx, |shell, cx| shell.apply_lid_sleep_precheck(probe, cx));
        })
        .detach();
    }

    /// Applies the off-thread `SleepDisabled` and battery reads while approval is pending: an already-disabled sleep skips the toast, and a failed read still asks, since the engage step re-reads it.
    pub(super) fn apply_lid_sleep_precheck(
        &mut self,
        (sleep_disabled, battery_percent): (Result<bool, CoreError>, Result<Option<u8>, CoreError>),
        cx: &mut Context<Self>,
    ) {
        if self.lid_sleep.state != LidSleepState::AwaitingApproval {
            return;
        }
        match battery_percent {
            Ok(percent) => self.lid_sleep.battery_percent = percent,
            Err(err) => eprintln!("owo-mux failed to read battery level: {err}"),
        }
        match sleep_disabled {
            Ok(true) => {
                self.lid_sleep.state = LidSleepState::AlreadyDisabled;
                cx.notify();
                return;
            }
            Ok(false) => {}
            Err(err) => eprintln!("owo-mux failed to read pmset SleepDisabled: {err}"),
        }
        if self
            .lid_sleep
            .battery_percent
            .is_some_and(|percent| percent < LID_SLEEP_MIN_BATTERY_PERCENT)
        {
            self.lid_sleep.state = LidSleepState::Off;
            return;
        }
        let request = ToastRequest::new(
            ToastKind::NeedsAttention,
            "Keep the Mac awake with the lid closed?",
        )
        .with_body(
            "On battery, macOS sleeps when the lid closes. Allow asks for your admin password to run `pmset -a disablesleep 1`; OwO turns sleep back on when Keep Alive stops, the last local Session ends, the battery drops below 20%, or OwO quits.",
        )
        .with_action(ToastActionButton::new(
            "Allow (admin)",
            ToastAction::ApproveLidSleepOverride,
        ))
        .with_dedupe_key(LID_SLEEP_APPROVAL_DEDUPE_KEY);
        let outcome = self.push_toast(request, cx);
        if outcome.shown {
            self.lid_sleep.approval_toast = outcome.toast_id;
        } else {
            self.lid_sleep.state = LidSleepState::Declined;
            self.keep_alive_error = Some(
                "Lid-sleep approval toast is hidden by notification settings; the lid will sleep on battery."
                    .to_string(),
            );
            cx.notify();
        }
    }

    /// Runs the admin-authorized `disablesleep 1` the user just approved, off the UI thread.
    pub(super) fn approve_lid_sleep_override(&mut self, cx: &mut Context<Self>) {
        self.lid_sleep.approval_toast = None;
        let Some(marker) = self.lid_sleep.marker.clone() else {
            return;
        };
        if self.lid_sleep.state != LidSleepState::AwaitingApproval {
            return;
        }
        self.lid_sleep.state = LidSleepState::Engaging;
        cx.spawn(async move |this, cx| {
            let outcome = spawn_on_qos_queue(ThreadQosClass::UserInitiated, move || {
                engage_lid_sleep_override(&mut LiveSleepOverride, &marker)
            })
            .await;
            let _ = this.update(cx, |shell, cx| shell.apply_lid_sleep_engage(outcome, cx));
        })
        .detach();
    }

    pub(super) fn apply_lid_sleep_engage(
        &mut self,
        outcome: Result<EngageOutcome, CoreError>,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            Ok(EngageOutcome::Engaged) => {
                self.lid_sleep.state = LidSleepState::Engaged;
                self.start_lid_sleep_battery_poll(cx);
            }
            Ok(EngageOutcome::AlreadyDisabled) => {
                self.lid_sleep.state = LidSleepState::AlreadyDisabled;
            }
            Err(err) => {
                self.lid_sleep.state = LidSleepState::Declined;
                self.warn_lid_sleep(
                    "The lid will sleep on battery",
                    format!("Keep Alive couldn't turn off lid-close sleep: {err}"),
                    cx,
                );
            }
        }
        self.reconcile_lid_sleep_override(cx);
        cx.notify();
    }

    /// Re-reads the battery level every minute while engaged so the 20% safety valve can fire.
    pub(super) fn start_lid_sleep_battery_poll(&mut self, cx: &mut Context<Self>) {
        self.lid_sleep.battery_poll_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(LID_SLEEP_BATTERY_POLL_INTERVAL)
                    .await;
                let percent = spawn_on_qos_queue(ThreadQosClass::Background, || {
                    LiveSleepOverride.battery_percent()
                })
                .await;
                let still_engaged = this.update(cx, |shell, cx| {
                    match percent {
                        Ok(percent) => shell.lid_sleep.battery_percent = percent,
                        Err(err) => eprintln!("owo-mux failed to read battery level: {err}"),
                    }
                    shell.reconcile_lid_sleep_override(cx);
                    shell.lid_sleep.state == LidSleepState::Engaged
                });
                if !matches!(still_engaged, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Deletes the marker so the root watchdog runs `pmset -a disablesleep 0` (no second admin prompt).
    pub(super) fn release_lid_sleep_marker(&mut self) -> Result<(), CoreError> {
        self.lid_sleep.state = LidSleepState::Off;
        self.lid_sleep.released_at = Some(Instant::now());
        match self.lid_sleep.marker.as_deref() {
            Some(marker) => release_lid_sleep_override(marker),
            None => Ok(()),
        }
    }

    pub(super) fn warn_lid_sleep(&mut self, title: &str, body: String, cx: &mut Context<Self>) {
        let request = ToastRequest::new(ToastKind::Error, title).with_body(body);
        if !self.push_toast(request, cx).shown {
            eprintln!("owo-mux lid sleep warning (toast hidden): {title}");
        }
    }

    /// Toggles the persisted Keep Alive ("caffeine") preference and acquires or releases the macOS assertion cleanly (`RULE-025`).
    pub(crate) fn toggle_keep_alive_setting(&mut self, cx: &mut Context<Self>) {
        let next = !self.keep_alive.is_enabled();
        if let Err(err) = self.set_keep_alive_enabled(next, cx) {
            eprintln!("owo-mux failed to toggle Keep Alive assertion: {err}");
        }
    }

    /// Acquires or releases `KeepAliveController`'s macOS assertion, persists `keep_alive_enabled`, and refreshes power telemetry (`RULE-025`, `PROG-064`).
    pub(crate) fn set_keep_alive_enabled(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        let transition = if enabled {
            self.keep_alive.enable()
        } else {
            self.keep_alive.disable()
        };
        match transition {
            Ok(state) => {
                self.app_settings.keep_alive_enabled = state.enabled;
                self.keep_alive_error = None;
                self.last_error = None;
                if state.enabled {
                    if self.keep_alive_enabled_since.is_none() {
                        self.keep_alive_enabled_since = Some(Instant::now());
                    }
                    self.sync_keep_alive_power_observer();
                    self.trigger_keep_alive_environment_probe(cx);
                    self.reschedule_deadline_timer_if_sooner(cx);
                } else {
                    self.keep_alive_enabled_since = None;
                    self.sync_keep_alive_power_observer();
                    self.reschedule_deadline_timer(cx);
                }
                self.persist_settings_now();
                self.reconcile_lid_sleep_override(cx);
                let _ = self.push_built_in_webview_snapshot_if_active(true);
                cx.notify();
                Ok(())
            }
            Err(err) => {
                self.keep_alive_error = Some(err.to_string());
                self.set_last_error("cockpit.power", err.to_string());
                cx.notify();
                Err(err)
            }
        }
    }

    /// Toggles the unprivileged macOS Keep Alive IOKit assertion via headless MCP/CLI control, dismissing Sidebar menus only on success (`RULE-027`, `PROG-064`).
    pub(super) fn apply_keep_alive_toggle(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<JsonValue, ControlError> {
        let next = !self.keep_alive.is_enabled();
        self.set_keep_alive_enabled(next, cx)?;
        self.sidebar_rename = None;
        self.sidebar_context_menu = None;
        self.buddy_picker = None;
        let controller = self.runtime.controller();
        let summary = self
            .keep_alive
            .summary(controller.hosts(), controller.sessions());
        Ok(serialize_keep_alive_payload(
            &summary,
            false,
            self.keep_alive_error.as_deref(),
        ))
    }

    /// Dispatches macOS IOKit/CoreGraphics power and display probes on a `QOS_CLASS_UTILITY` background task off the GPUI main thread.
    ///
    /// Triggered on Keep Alive enable and by event-driven `MacOsPowerEnvironmentObserver` wakeups
    /// (falling back to `POWER_ENV_FALLBACK_POLL_INTERVAL_MS` only if OS registration failed).
    pub(super) fn trigger_keep_alive_environment_probe(&mut self, cx: &mut Context<Self>) {
        if self.sim_mode {
            return;
        }
        if self.power_env_observer.is_none() && self.keep_alive.is_enabled() {
            let now_ms = self.elapsed_ms();
            self.power_probe_fallback_next_ms =
                Some(now_ms.saturating_add(POWER_ENV_FALLBACK_POLL_INTERVAL_MS));
        }
        if self.power_probe_in_flight {
            self.power_probe_requeue = true;
            return;
        }
        self.power_probe_in_flight = true;
        self.power_probe_requeue = false;
        cx.spawn(async move |this, cx| {
            let outcome =
                spawn_on_qos_queue(ThreadQosClass::Utility, probe_macos_power_environment).await;
            let _ = this.update(cx, |shell, cx| {
                shell.power_probe_in_flight = false;
                let changed = match outcome {
                    Ok(env) => {
                        let cleared_error = shell.keep_alive_error.take().is_some();
                        shell.keep_alive.apply_probed_environment(env) || cleared_error
                    }
                    Err(err) => {
                        if !shell.keep_alive.is_enabled() {
                            false
                        } else {
                            let next_error = Some(err.to_string());
                            let changed = shell.keep_alive_error != next_error;
                            shell.keep_alive_error = next_error;
                            changed
                        }
                    }
                };
                if changed {
                    let mask = route_panel_dirty_mask(FrameDirtyInputs {
                        status_bar_changed: true,
                        ..Default::default()
                    });
                    shell.notify_panels(mask, cx);
                    let _ = shell.push_built_in_webview_snapshot_if_active(false);
                }
                shell.reconcile_lid_sleep_override(cx);
                if std::mem::replace(&mut shell.power_probe_requeue, false)
                    && shell.keep_alive.is_enabled()
                {
                    shell.trigger_keep_alive_environment_probe(cx);
                }
            });
        })
        .detach();
    }
}
