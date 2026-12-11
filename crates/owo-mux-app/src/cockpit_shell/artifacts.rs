use super::*;

/// One candidate queued in a batched remote SSH artifact existence probe (`#284`).
pub(super) struct RemoteArtifactProbeItem {
    /// Snapshot of the discovered or archived artifact when the probe was dispatched.
    pub(super) artifact: DiscoveredArtifact,
    /// `true` when this entry came from the Session's missing archive rather than the visible list.
    pub(super) is_archived: bool,
    /// Normalized allowlisted remote request used for both probing and cache eviction.
    pub(super) resolved_request: RemoteArtifactRequest,
}

/// Existence check outcome for a single local file artifact on disk (`#284`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LocalArtifactExistence {
    /// Local file exists and passes `ArtifactResolver` validation.
    Exists,
    /// Local file was explicitly reported as `ArtifactError::PathNotFound`.
    Missing,
    /// Existence could not be determined safely (relative path without CWD or non-NotFound error); never prune.
    Unknown,
}

/// Summary of local file artifact pruning and restoration performed for one Session (`#284`).
#[derive(Debug, Default)]
pub(super) struct LocalArtifactReconcileOutcome {
    /// Visible local artifacts pruned and archived because their files no longer existed on disk.
    pub(super) pruned: Vec<DiscoveredArtifact>,
    /// Number of previously archived local artifacts restored because their files exist again.
    pub(super) restored_count: usize,
}

/// Checks whether a local `DiscoveredArtifactTarget::FilePath` exists on disk using `ArtifactResolver` (`RULE-027`, `#284`).
pub(super) fn check_local_artifact_existence(
    raw_path: &str,
    session_cwd: Option<&str>,
) -> LocalArtifactExistence {
    let resolved_path = resolve_relative_artifact_path(raw_path, session_cwd);
    if !resolved_path.starts_with('/') && !resolved_path.starts_with("~/") {
        return LocalArtifactExistence::Unknown;
    }
    match ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlFile(resolved_path)) {
        Ok(_) => LocalArtifactExistence::Exists,
        Err(ArtifactError::PathNotFound { .. }) => LocalArtifactExistence::Missing,
        Err(_) => LocalArtifactExistence::Unknown,
    }
}

/// Reconciles local `FilePath` artifacts for `session_id`: prunes missing visible files into the missing archive and restores archived files that exist again (`#284`).
pub(super) fn reconcile_local_session_artifacts<S: SessionBackend, T: TerminalBackend>(
    runtime: &mut CockpitRuntime<S, T>,
    session_id: SessionId,
) -> LocalArtifactReconcileOutcome {
    let Some(session) = runtime.controller().session(session_id) else {
        return LocalArtifactReconcileOutcome::default();
    };
    let local_host_id = runtime.local_host_id().clone();
    let session_cwd = session.working_directory.clone();

    let missing_keys: Vec<String> = runtime
        .session_artifacts(session_id)
        .iter()
        .filter(|item| !item.is_remote_file && item.host_id == local_host_id)
        .filter_map(|item| match &item.target {
            DiscoveredArtifactTarget::FilePath(path)
                if check_local_artifact_existence(path, session_cwd.as_deref())
                    == LocalArtifactExistence::Missing =>
            {
                Some(item.dedup_key.clone())
            }
            _ => None,
        })
        .collect();

    let to_restore: Vec<DiscoveredArtifact> = runtime
        .missing_session_artifacts(session_id)
        .iter()
        .filter(|item| !item.is_remote_file && item.host_id == local_host_id)
        .filter(|item| match &item.target {
            DiscoveredArtifactTarget::FilePath(path) => {
                check_local_artifact_existence(path, session_cwd.as_deref())
                    == LocalArtifactExistence::Exists
            }
            _ => false,
        })
        .cloned()
        .collect();

    let mut outcome = LocalArtifactReconcileOutcome::default();
    for dedup_key in missing_keys {
        if let Some(removed) = runtime.prune_missing_session_artifact(session_id, &dedup_key) {
            outcome.pruned.push(removed);
        }
    }
    for artifact in to_restore {
        if runtime.restore_session_artifact(artifact) {
            outcome.restored_count = outcome.restored_count.saturating_add(1);
        }
    }
    outcome
}

/// Returns `true` only when the main window is active, no modal or Buddy picker is open, and the Artifacts drawer tab is visible (`RULE-024`, `RULE-027`).
pub(super) const fn should_allow_artifact_hover_preview(
    window_is_active: bool,
    has_open_modal_overlay: bool,
    buddy_picker_open: bool,
    artifact_panel_visible: bool,
) -> bool {
    window_is_active && !has_open_modal_overlay && !buddy_picker_open && artifact_panel_visible
}

impl CockpitShell {
    /// Starts the 350 ms background Artifact hot-reload task ONLY while a headless local Artifact server is active, cancelling it otherwise.
    pub(super) fn sync_artifact_hot_reload_task(&mut self, cx: &mut Context<Self>) {
        if self.sim_mode {
            self.hot_reload_task = None;
            return;
        }
        let has_local_artifact = self.artifact_panel.hot_reload_handle().is_some();
        if !has_local_artifact {
            self.hot_reload_task = None;
            return;
        }
        if self.hot_reload_task.is_some() {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(ARTIFACT_HOT_RELOAD_INTERVAL)
                    .await;
                let handle =
                    match this.update(cx, |shell, _cx| shell.artifact_panel.hot_reload_handle()) {
                        Ok(Some(handle)) => handle,
                        Ok(None) | Err(_) => break,
                    };
                let poll_outcome =
                    spawn_on_qos_queue(ThreadQosClass::Utility, move || handle.poll_hot_reload())
                        .await;
                let update_result = match poll_outcome {
                    Ok(Some(new_revision)) => this.update(cx, |shell, cx| {
                        shell.artifact_panel.apply_hot_reload(new_revision);
                        shell.notify_panels(
                            route_panel_dirty_mask(FrameDirtyInputs {
                                artifact_reload_changed: true,
                                ..Default::default()
                            }),
                            cx,
                        );
                    }),
                    Ok(None) => Ok(()),
                    Err(err) => this.update(cx, |shell, cx| {
                        shell.artifact_panel.set_error(err.to_string());
                        shell.notify_panels(
                            route_panel_dirty_mask(FrameDirtyInputs {
                                artifact_reload_changed: true,
                                ..Default::default()
                            }),
                            cx,
                        );
                    }),
                };
                if update_result.is_err() {
                    break;
                }
            }
            let _ = this.update(cx, |shell, _cx| {
                shell.hot_reload_task = None;
            });
        });
        self.hot_reload_task = Some(task);
    }

    /// Invalidates in-flight remote Artifact pulls and immediately deletes the `0o700` temp cache on disk before exit.
    ///
    /// Calls `RemoteArtifactCache::cleanup` explicitly so `[NSApp terminate:]` cannot leak any
    /// retained `fetch-*` directories even when detached background tasks still hold `Arc` clones.
    pub(crate) fn cleanup_remote_artifact_cache(&mut self) {
        self.dismiss_artifact_hover_preview_internal();
        self.remote_artifact_fetch.invalidate();
        self.cached_remote_artifacts.clear();
        if let Some(cache) = self.remote_artifact_cache.take() {
            cache.cleanup();
        }
    }

    /// Toggles the `Artifacts` tab inside the unified right drawer (`Cmd+Shift+A`).
    pub(crate) fn toggle_artifact_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_context_override = None;
        self.focus_center_terminal(window, cx);
        match self.runtime.toggle_panel(PanelSlot::Artifact) {
            Ok(visible) => {
                self.sync_right_drawer_side_effects(cx);
                if !visible {
                    self.focus_center_terminal(window, cx);
                }
                self.last_error = None;
            }
            Err(err) => {
                self.set_last_error("cockpit.artifacts", err.to_string());
            }
        }
        cx.notify();
    }

    /// Reloads the headless MCP Artifact host, surfacing any reload error in the panel banner.
    pub(crate) fn reload_artifact_panel(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self.artifact_panel.reload() {
            self.artifact_panel.set_error(err.to_string());
        }
        cx.notify();
    }

    /// Returns `true` while either the manual Refresh pulse or an async remote artifact existence probe is active (`#598`).
    pub(super) fn is_artifacts_refreshing(&self) -> bool {
        self.artifacts_refreshing || self.in_flight_artifact_probe_session.is_some()
    }

    /// Reconciles discovered artifacts for the active Session and refreshes the Artifacts drawer.
    pub(crate) fn refresh_discovered_artifacts(&mut self, cx: &mut Context<Self>) {
        const ARTIFACTS_REFRESH_MIN_PULSE_MS: u64 = 450;

        if self.is_artifacts_refreshing() {
            return;
        }
        self.artifacts_refreshing = true;
        self.reconcile_active_session_artifacts(true, cx);
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        cx.notify();

        self.artifacts_refresh_pulse_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(ARTIFACTS_REFRESH_MIN_PULSE_MS))
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.artifacts_refreshing = false;
                shell.artifacts_refresh_pulse_task = None;
                shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                cx.notify();
            });
        }));
    }

    /// Explicitly tears down any headless MCP `ArtifactPanelHost` state and loopback server.
    pub(crate) fn close_artifact_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_artifact_hover_preview_internal();
        self.artifact_panel.close();
        self.remote_artifact_fetch.invalidate();
        self.sync_artifact_hot_reload_task(cx);
        self.active_wasm_panel_id = None;
        self.focus_center_terminal(window, cx);
        cx.notify();
    }

    /// Returns `true` when the active Artifacts tab is visible, the main window is focused, and no modal or Buddy picker occludes previews (`RULE-027`).
    pub(super) fn can_show_artifact_hover_preview(&self) -> bool {
        should_allow_artifact_hover_preview(
            self.window_is_active,
            self.has_open_modal_overlay(),
            false,
            self.runtime
                .controller()
                .is_panel_visible(PanelSlot::Artifact),
        )
    }

    /// Immediately clears hover preview state, cancels pending timers/snapshots, and stops the preview loopback server (`RULE-025`).
    pub(super) fn dismiss_artifact_hover_preview_internal(&mut self) -> bool {
        let had_state = self.artifact_hover_preview.dismiss();
        let had_timer = self.artifact_preview_timer_task.take().is_some();
        let had_snapshot_task = self.artifact_preview_snapshot_task.take().is_some();
        self.artifact_snapshotter.cancel();
        let had_host = self.artifact_preview_host.active_url().is_some()
            || self.artifact_preview_host.error_message().is_some();
        self.artifact_preview_host.set_visible(false);
        self.artifact_preview_host.close();
        had_state || had_timer || had_snapshot_task || had_host
    }

    /// Starts or resets the debounced hover preview timer when the pointer enters an Artifacts list row (`#236`).
    pub(crate) fn handle_artifact_row_hover_enter(
        &mut self,
        item: DiscoveredArtifact,
        cx: &mut Context<Self>,
    ) {
        if !self.can_show_artifact_hover_preview() {
            return;
        }
        let Some(generation) = self.artifact_hover_preview.begin_hover(item) else {
            return;
        };
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(PREVIEW_HOVER_DEBOUNCE_MS))
                .await;
            let _ = this.update(cx, |shell, cx| {
                if !shell.can_show_artifact_hover_preview() {
                    if shell.dismiss_artifact_hover_preview_internal() {
                        shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                    }
                    return;
                }
                let Some(hovered_item) = shell
                    .artifact_hover_preview
                    .activate_debounced_hover(generation)
                else {
                    return;
                };
                shell.activate_debounced_artifact_preview(hovered_item, cx);
            });
        });
        self.artifact_preview_timer_task = Some(task);
    }

    /// Handles pointer leave on an Artifacts row, ignoring stale leaves after moving onto another row and applying a short leave grace to avoid row-gap flicker (`#236`).
    pub(crate) fn handle_artifact_row_hover_leave(
        &mut self,
        key: ArtifactPreviewKey,
        cx: &mut Context<Self>,
    ) {
        match self.artifact_hover_preview.clear_hover_if_matches(&key) {
            HoverLeaveOutcome::Ignored => {}
            HoverLeaveOutcome::DismissedImmediately => {
                self.artifact_preview_timer_task = None;
            }
            HoverLeaveOutcome::ScheduleGrace { generation } => {
                let task = cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(PREVIEW_HOVER_LEAVE_GRACE_MS))
                        .await;
                    let _ = this.update(cx, |shell, cx| {
                        if shell.artifact_hover_preview.finish_leave_grace(generation) {
                            shell.artifact_preview_timer_task = None;
                            shell.artifact_preview_snapshot_task = None;
                            shell.artifact_snapshotter.cancel();
                            shell.artifact_preview_host.set_visible(false);
                            shell.artifact_preview_host.close();
                            shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                        }
                    });
                });
                self.artifact_preview_timer_task = Some(task);
            }
        }
    }

    /// Resolves a validated `ResolvedArtifact` from the bounded desktop thumbnail cache (`0 ms`) or kicks off an offscreen `1440×900` `WKWebView` snapshot (`RULE-027`, `#252`).
    pub(super) fn load_resolved_artifact_preview(
        &mut self,
        key: ArtifactPreviewKey,
        title: String,
        resolved: ResolvedArtifact,
        existing_fetch_generation: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let cache_key = ArtifactSnapshotCacheKey::from_resolved(&resolved, None);
        if let Some(cached_image) = self.artifact_snapshot_cache.get(&cache_key) {
            self.artifact_preview_snapshot_task = None;
            self.artifact_snapshotter.cancel();
            self.artifact_preview_host.close();
            if let Some(fetch_gen) = existing_fetch_generation {
                let _ = self.artifact_hover_preview.complete_preview_ready(
                    fetch_gen,
                    &key,
                    cached_image,
                );
            } else {
                self.artifact_hover_preview
                    .set_preview_ready(key, title, cached_image);
            }
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            return;
        }

        if let Err(err) = self.artifact_preview_host.open_artifact(resolved) {
            self.artifact_preview_snapshot_task = None;
            self.artifact_snapshotter.cancel();
            self.artifact_preview_host.close();
            if let Some(fetch_gen) = existing_fetch_generation {
                let _ = self.artifact_hover_preview.complete_preview_error(
                    fetch_gen,
                    &key,
                    err.to_string(),
                );
            } else {
                self.artifact_hover_preview
                    .set_preview_error(key, title, err.to_string());
            }
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            return;
        }

        let Some(target_url) = self.artifact_preview_host.active_url().map(str::to_owned) else {
            self.artifact_preview_snapshot_task = None;
            self.artifact_snapshotter.cancel();
            self.artifact_preview_host.close();
            let message = "preview target URL unavailable".to_string();
            if let Some(fetch_gen) = existing_fetch_generation {
                let _ = self
                    .artifact_hover_preview
                    .complete_preview_error(fetch_gen, &key, message);
            } else {
                self.artifact_hover_preview
                    .set_preview_error(key, title, message);
            }
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            return;
        };

        let fetch_generation = match existing_fetch_generation {
            Some(gen_id) => gen_id,
            None => self
                .artifact_hover_preview
                .set_preview_loading(key.clone(), title.clone()),
        };
        self.start_artifact_preview_snapshot(fetch_generation, key, target_url, cache_key, cx);
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
    }

    /// Launches an offscreen `1440×900` `WKWebView` snapshot for `target_url` and bridges its main-thread callback via `wakeup_channel()` (`#252`).
    pub(super) fn start_artifact_preview_snapshot(
        &mut self,
        fetch_generation: u64,
        key: ArtifactPreviewKey,
        target_url: String,
        cache_key: ArtifactSnapshotCacheKey,
        cx: &mut Context<Self>,
    ) {
        self.artifact_preview_snapshot_task = None;
        let result_slot: Arc<Mutex<Option<Result<CapturedArtifactSnapshot, CoreError>>>> =
            Arc::new(Mutex::new(None));
        let (wakeup_signal, wakeup_rx) = wakeup_channel();
        let slot_for_callback = Arc::clone(&result_slot);

        if let Err(err) = self
            .artifact_snapshotter
            .capture_url(&target_url, move |res| {
                match slot_for_callback.lock() {
                    Ok(mut guard) => *guard = Some(res),
                    Err(poisoned) => *poisoned.into_inner() = Some(res),
                }
                wakeup_signal.signal();
            })
        {
            self.artifact_preview_host.close();
            let _ = self.artifact_hover_preview.complete_preview_error(
                fetch_generation,
                &key,
                err.to_string(),
            );
            return;
        }

        let task = cx.spawn(async move |this, cx| {
            wakeup_rx.wait().await;
            let outcome = match result_slot.lock() {
                Ok(mut guard) => guard.take(),
                Err(poisoned) => poisoned.into_inner().take(),
            };
            let Some(outcome) = outcome else {
                return;
            };
            let _ = this.update(cx, |shell, cx| {
                if !shell.can_show_artifact_hover_preview() {
                    return;
                }
                if !shell
                    .artifact_hover_preview
                    .is_current_fetch(fetch_generation, &key)
                {
                    return;
                }
                shell.artifact_preview_snapshot_task = None;
                shell.artifact_preview_host.close();
                match outcome {
                    Ok(captured) => {
                        let image = Arc::clone(&captured.image);
                        shell
                            .artifact_snapshot_cache
                            .insert(cache_key, captured.image);
                        if shell.artifact_hover_preview.complete_preview_ready(
                            fetch_generation,
                            &key,
                            image,
                        ) {
                            shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                        }
                    }
                    Err(err) => {
                        if shell.artifact_hover_preview.complete_preview_error(
                            fetch_generation,
                            &key,
                            err.to_string(),
                        ) {
                            shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                        }
                    }
                }
            });
        });
        self.artifact_preview_snapshot_task = Some(task);
    }

    /// Builds a normalized `(RemoteArtifactRequest, Option<fallback_host>)` for remote `DiscoveredArtifact` entries (`RULE-027`).
    pub(super) fn remote_request_for_discovered_artifact(
        &self,
        item: &DiscoveredArtifact,
    ) -> Option<(RemoteArtifactRequest, Option<String>)> {
        match &item.target {
            DiscoveredArtifactTarget::RemotePull { host } => {
                let explicit_title = item
                    .is_explicit_artifact_block()
                    .then(|| item.title.clone());
                let local_host_id = self.runtime.local_host_id();
                let fallback_host = self
                    .runtime
                    .controller()
                    .session(item.session_id)
                    .map(|session| &session.host_id)
                    .filter(|host_id| *host_id != local_host_id)
                    .or_else(|| (&item.host_id != local_host_id).then_some(&item.host_id))
                    .map(|host_id| host_id.as_str().to_string());
                Some((
                    RemoteArtifactRequest::ArtifactPull {
                        host: host.clone(),
                        title: explicit_title,
                    },
                    fallback_host,
                ))
            }
            DiscoveredArtifactTarget::FilePath(path) if item.is_remote_file => {
                let cwd = self
                    .runtime
                    .controller()
                    .session(item.session_id)
                    .and_then(|session| session.working_directory.as_deref());
                let resolved_path = resolve_relative_artifact_path(path, cwd);
                Some((
                    RemoteArtifactRequest::RemoteFile {
                        host: item.host_id.as_str().to_string(),
                        remote_path: resolved_path,
                    },
                    None,
                ))
            }
            DiscoveredArtifactTarget::FilePath(_) | DiscoveredArtifactTarget::Url(_) => None,
        }
    }

    /// Returns the shared process-scoped `0o700` remote artifact cache, initializing it lazily on first use (`RULE-027`).
    pub(super) fn ensure_remote_artifact_cache(
        &mut self,
    ) -> Result<Arc<RemoteArtifactCache>, RemoteArtifactError> {
        match &self.remote_artifact_cache {
            Some(existing) => Ok(Arc::clone(existing)),
            None => {
                let shared = Arc::new(RemoteArtifactCache::new()?);
                self.remote_artifact_cache = Some(Arc::clone(&shared));
                Ok(shared)
            }
        }
    }

    /// Evicts any cached hover-preview desktop thumbnail matching a local artifact path (raw, CWD-resolved, and tilde-expanded).
    pub(super) fn evict_snapshot_for_local_path(&mut self, session_id: SessionId, raw_path: &str) {
        self.artifact_snapshot_cache.evict_target(raw_path);
        let cwd = self
            .runtime
            .controller()
            .session(session_id)
            .and_then(|session| session.working_directory.as_deref());
        let resolved_path = resolve_relative_artifact_path(raw_path, cwd);
        if resolved_path != raw_path {
            self.artifact_snapshot_cache.evict_target(&resolved_path);
        }
        if let Ok(expanded) = expand_tilde_path(&resolved_path) {
            self.artifact_snapshot_cache
                .evict_target(&expanded.to_string_lossy());
        }
    }

    /// Removes a confirmed-missing artifact from `session_id` (archiving it in the bounded missing set),
    /// dismisses any matching hover preview, and evicts stale cached remote/snapshot data without setting an error banner (`#284`).
    ///
    /// When `expected_last_seen_seq` is `Some(seq)`, skips pruning if `session_id` has since recorded a newer sighting for `dedup_key`.
    pub(super) fn prune_missing_discovered_artifact_without_notify(
        &mut self,
        session_id: SessionId,
        dedup_key: &str,
        expected_last_seen_seq: Option<u64>,
        remote_request: Option<&RemoteArtifactRequest>,
    ) -> bool {
        if let Some(expected_seq) = expected_last_seen_seq
            && let Some(current) = self
                .runtime
                .session_artifacts(session_id)
                .iter()
                .find(|entry| entry.dedup_key == dedup_key)
            && current.last_seen_seq > expected_seq
        {
            return false;
        }

        let removed = self
            .runtime
            .prune_missing_session_artifact(session_id, dedup_key);
        let key = ArtifactPreviewKey {
            session_id,
            dedup_key: dedup_key.to_string(),
        };
        let mut changed = removed.is_some();

        if self.artifact_hover_preview.matches_key(&key) {
            changed |= self.dismiss_artifact_hover_preview_internal();
        }

        let resolved_remote_req = remote_request.cloned().or_else(|| {
            removed.as_ref().and_then(|item| {
                let (req, fallback_host) = self.remote_request_for_discovered_artifact(item)?;
                resolve_remote_artifact_request(
                    &req,
                    fallback_host.as_deref(),
                    &self.remote_host_configs,
                )
                .ok()
                .map(|(_, normalized)| normalized)
            })
        });
        if let Some(req) = resolved_remote_req
            && let Some(evicted) = self.cached_remote_artifacts.remove(&req)
        {
            self.artifact_snapshot_cache
                .evict_target(&evicted.local_path.to_string_lossy());
            if let Some(cache) = &self.remote_artifact_cache {
                cache.remove_fetch_dir(&evicted.fetch_dir);
            }
        }

        if let Some(item) = &removed
            && !item.is_remote_file
            && let DiscoveredArtifactTarget::FilePath(path) = &item.target
        {
            self.evict_snapshot_for_local_path(session_id, path);
        }

        changed
    }

    /// Prunes a confirmed-missing artifact and notifies `PanelDirtyMask::RIGHT_DRAWER` when state changed (`RULE-027`, `#284`).
    pub(super) fn prune_missing_discovered_artifact(
        &mut self,
        session_id: SessionId,
        dedup_key: &str,
        expected_last_seen_seq: Option<u64>,
        remote_request: Option<&RemoteArtifactRequest>,
        cx: &mut Context<Self>,
    ) {
        if self.prune_missing_discovered_artifact_without_notify(
            session_id,
            dedup_key,
            expected_last_seen_seq,
            remote_request,
        ) {
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        }
    }

    /// Reconciles active Session local and remote artifacts against disk/SSH existence, scans all open Session viewports,
    /// indexes recent local store artifacts, and prunes/restores confirmed missing files (`#284`, `#749`).
    pub(super) fn reconcile_active_session_artifacts(
        &mut self,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        if self.sim_mode {
            return;
        }
        let mut discovery_changed = false;
        match self.runtime.scan_all_session_artifact_viewports() {
            Ok(updated) => discovery_changed |= updated,
            Err(err) => self.set_last_error("cockpit.artifacts", err.to_string()),
        }
        discovery_changed |= self.runtime.index_local_artifact_store();

        let Some(session_id) = self.runtime.controller().active_session_id() else {
            if discovery_changed {
                self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            }
            return;
        };

        let local_outcome = reconcile_local_session_artifacts(&mut self.runtime, session_id);
        let mut local_changed = discovery_changed || local_outcome.restored_count > 0;
        for pruned in local_outcome.pruned {
            local_changed = true;
            let key = ArtifactPreviewKey::from_artifact(&pruned);
            if self.artifact_hover_preview.matches_key(&key) {
                self.dismiss_artifact_hover_preview_internal();
            }
            if let DiscoveredArtifactTarget::FilePath(path) = &pruned.target {
                self.evict_snapshot_for_local_path(session_id, path);
            }
        }
        if local_changed {
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        }

        if !force && self.in_flight_artifact_probe_session == Some(session_id) {
            return;
        }

        let mut seen_keys: HashSet<String> = HashSet::new();
        let mut grouped_batches: BTreeMap<HostId, Vec<RemoteArtifactProbeItem>> = BTreeMap::new();
        let candidates: Vec<(DiscoveredArtifact, bool)> = self
            .runtime
            .session_artifacts(session_id)
            .iter()
            .cloned()
            .map(|item| (item, false))
            .chain(
                self.runtime
                    .missing_session_artifacts(session_id)
                    .iter()
                    .cloned()
                    .map(|item| (item, true)),
            )
            .collect();

        for (artifact, is_archived) in candidates {
            if !seen_keys.insert(artifact.dedup_key.clone()) {
                continue;
            }
            let Some((raw_request, fallback_host)) =
                self.remote_request_for_discovered_artifact(&artifact)
            else {
                continue;
            };
            let Ok((host_config, resolved_request)) = resolve_remote_artifact_request(
                &raw_request,
                fallback_host.as_deref(),
                &self.remote_host_configs,
            ) else {
                continue;
            };
            if build_remote_artifact_fetch_command(&resolved_request).is_err() {
                continue;
            }
            grouped_batches
                .entry(host_config.id.clone())
                .or_default()
                .push(RemoteArtifactProbeItem {
                    artifact,
                    is_archived,
                    resolved_request,
                });
        }

        if grouped_batches.is_empty() {
            return;
        }

        self.artifact_probe_generation = self.artifact_probe_generation.saturating_add(1);
        let generation = self.artifact_probe_generation;
        self.in_flight_artifact_probe_session = Some(session_id);
        let remote_host_configs = self.remote_host_configs.clone();

        self.artifact_probe_task = Some(cx.spawn(async move |this, cx| {
            let probe_results = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                let mut resolved_outcomes: Vec<(RemoteArtifactProbeItem, RemoteArtifactExistence)> =
                    Vec::new();
                for (host_id, entries) in grouped_batches {
                    let requests: Vec<RemoteArtifactRequest> = entries
                        .iter()
                        .map(|entry| entry.resolved_request.clone())
                        .collect();
                    let Ok(statuses) = probe_remote_artifacts_existence(
                        host_id.as_str(),
                        &requests,
                        &remote_host_configs,
                    ) else {
                        continue;
                    };
                    for (entry, maybe_status) in entries.into_iter().zip(statuses) {
                        if let Some(status) = maybe_status {
                            resolved_outcomes.push((entry, status));
                        }
                    }
                }
                resolved_outcomes
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                if shell.artifact_probe_generation != generation {
                    return;
                }
                shell.in_flight_artifact_probe_session = None;
                shell.artifact_probe_task = None;
                if shell.runtime.controller().session(session_id).is_none() {
                    return;
                }
                let mut changed = false;
                for (entry, existence) in probe_results {
                    match (entry.is_archived, existence) {
                        (false, RemoteArtifactExistence::Missing) => {
                            changed |= shell.prune_missing_discovered_artifact_without_notify(
                                session_id,
                                &entry.artifact.dedup_key,
                                Some(entry.artifact.last_seen_seq),
                                Some(&entry.resolved_request),
                            );
                        }
                        (true, RemoteArtifactExistence::Exists) => {
                            changed |= shell.runtime.restore_session_artifact(entry.artifact);
                        }
                        (false, RemoteArtifactExistence::Exists)
                        | (true, RemoteArtifactExistence::Missing) => {}
                    }
                }
                if changed || !shell.artifacts_refreshing {
                    shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                    cx.notify();
                }
            });
        }));
    }

    /// Loads a local file or remote SSH artifact into the isolated bottom hover preview host after debounce fires (`#236`); claude.ai URLs get a link card with no webview load (`#383`).
    pub(super) fn activate_debounced_artifact_preview(
        &mut self,
        item: DiscoveredArtifact,
        cx: &mut Context<Self>,
    ) {
        let key = ArtifactPreviewKey::from_artifact(&item);
        let title = item.title.clone();

        if uses_link_card_preview(&item.target) {
            self.artifact_preview_snapshot_task = None;
            self.artifact_snapshotter.cancel();
            self.artifact_preview_host.close();
            self.artifact_hover_preview
                .set_preview_link_card(key, title);
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            return;
        }

        if let Some((request, fallback_host)) = self.remote_request_for_discovered_artifact(&item) {
            self.start_remote_artifact_preview_fetch(
                key,
                item.last_seen_seq,
                title,
                request,
                fallback_host.as_deref(),
                cx,
            );
            return;
        }

        let resolved_result: Result<ResolvedArtifact, ArtifactError> = match &item.target {
            DiscoveredArtifactTarget::Url(_) => Err(ArtifactError::Io {
                context: "preview claude.ai artifact".into(),
                message: "URL previews show a link card, never a webview".into(),
            }),
            DiscoveredArtifactTarget::FilePath(path) => {
                let cwd = self
                    .runtime
                    .controller()
                    .session(item.session_id)
                    .and_then(|session| session.working_directory.as_deref());
                let resolved_path = resolve_relative_artifact_path(path, cwd);
                ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlFile(resolved_path))
            }
            DiscoveredArtifactTarget::RemotePull { .. } => Err(ArtifactError::Io {
                context: "preview remote artifact".into(),
                message: "remote preview request unavailable".into(),
            }),
        };

        match resolved_result {
            Ok(resolved) => {
                self.load_resolved_artifact_preview(key, title, resolved, None, cx);
            }
            Err(ArtifactError::PathNotFound { .. }) => {
                self.prune_missing_discovered_artifact(
                    item.session_id,
                    &item.dedup_key,
                    Some(item.last_seen_seq),
                    None,
                    cx,
                );
            }
            Err(err) => {
                self.artifact_preview_snapshot_task = None;
                self.artifact_snapshotter.cancel();
                self.artifact_preview_host.close();
                self.artifact_hover_preview
                    .set_preview_error(key, title, err.to_string());
                self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            }
        }
    }

    /// Resolves a remote HTML artifact from the session cache immediately or pulls it asynchronously for hover preview without opening the external browser (`#236`, `#252`).
    pub(super) fn start_remote_artifact_preview_fetch(
        &mut self,
        key: ArtifactPreviewKey,
        expected_last_seen_seq: u64,
        title: String,
        request: RemoteArtifactRequest,
        fallback_host: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let (_host_config, resolved_request) = match resolve_remote_artifact_request(
            &request,
            fallback_host,
            &self.remote_host_configs,
        ) {
            Ok(resolved) => resolved,
            Err(err) => {
                self.artifact_preview_snapshot_task = None;
                self.artifact_snapshotter.cancel();
                self.artifact_preview_host.close();
                self.artifact_hover_preview
                    .set_preview_error(key, title, err.to_string());
                self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                return;
            }
        };

        if let Some(cached) =
            lookup_cached_remote_artifact(&self.cached_remote_artifacts, &resolved_request)
        {
            let resolved = cached.resolved_artifact.clone();
            self.load_resolved_artifact_preview(key, title, resolved, None, cx);
            return;
        }

        if let Err(err) = build_remote_artifact_fetch_command(&resolved_request) {
            self.artifact_preview_snapshot_task = None;
            self.artifact_snapshotter.cancel();
            self.artifact_preview_host.close();
            self.artifact_hover_preview
                .set_preview_error(key, title, err.to_string());
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
            return;
        }

        let cache = match self.ensure_remote_artifact_cache() {
            Ok(cache) => cache,
            Err(err) => {
                self.artifact_preview_snapshot_task = None;
                self.artifact_snapshotter.cancel();
                self.artifact_preview_host.close();
                self.artifact_hover_preview
                    .set_preview_error(key, title, err.to_string());
                self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                return;
            }
        };

        self.artifact_preview_snapshot_task = None;
        self.artifact_snapshotter.cancel();
        self.artifact_preview_host.set_visible(false);
        self.artifact_preview_host.close();
        let fetch_generation = self
            .artifact_hover_preview
            .set_preview_loading(key.clone(), title.clone());
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);

        let remote_host_configs = self.remote_host_configs.clone();
        let cache_for_task = Arc::clone(&cache);
        let request_for_cache = resolved_request.clone();

        cx.spawn(async move |this, cx| {
            let fetch_result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                fetch_remote_artifact(&resolved_request, &remote_host_configs, &cache_for_task)
            })
            .await;

            let _ = this.update(cx, |shell, cx| match fetch_result {
                Ok(fetched) => {
                    if shell.remote_artifact_cache.is_some() {
                        shell
                            .cached_remote_artifacts
                            .insert(request_for_cache, fetched.clone());
                    } else {
                        cache.remove_fetch_dir(&fetched.fetch_dir);
                        return;
                    }
                    if !shell.can_show_artifact_hover_preview()
                        || !shell
                            .artifact_hover_preview
                            .is_current_fetch(fetch_generation, &key)
                    {
                        return;
                    }
                    shell.load_resolved_artifact_preview(
                        key,
                        title,
                        fetched.resolved_artifact,
                        Some(fetch_generation),
                        cx,
                    );
                }
                Err(err) => {
                    if matches!(err, RemoteArtifactError::RemoteNotFound { .. }) {
                        shell.prune_missing_discovered_artifact(
                            key.session_id,
                            &key.dedup_key,
                            Some(expected_last_seen_seq),
                            Some(&request_for_cache),
                            cx,
                        );
                        return;
                    }
                    if shell.can_show_artifact_hover_preview()
                        && shell.artifact_hover_preview.complete_preview_error(
                            fetch_generation,
                            &key,
                            err.to_string(),
                        )
                    {
                        shell.artifact_preview_host.close();
                        shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Opens the currently active Center Stage local HTML artifact in the external system browser.
    pub(crate) fn open_center_artifact_in_external_browser(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) {
        self.open_local_path_in_system_with_banner(&path.to_string_lossy(), true, cx);
        cx.notify();
    }

    /// Publishes the active Center Stage local HTML artifact as a secret GitHub Gist off the UI thread and copies its preview link (`#459`).
    pub(crate) fn share_center_stage_artifact(
        &mut self,
        path: PathBuf,
        title: String,
        cx: &mut Context<Self>,
    ) {
        let share_key = center_artifact_share_key(&path);
        self.start_html_artifact_gist_share(share_key, path, title, cx);
    }

    /// Shares a discovered artifact from the Right Drawer: copies Claude artifact URLs directly or publishes HTML artifacts as a secret Gist (`#459`).
    pub(crate) fn share_discovered_artifact(
        &mut self,
        item: DiscoveredArtifact,
        cx: &mut Context<Self>,
    ) {
        let Some(dispatch) = plan_discovered_artifact_share(&item) else {
            let _ = self.push_toast(
                ToastRequest::new(ToastKind::Error, "Share failed")
                    .with_body("Only HTML artifacts and Claude URLs can be shared"),
                cx,
            );
            return;
        };
        match dispatch {
            ArtifactShareDispatch::CopyUrl(url) => {
                self.copy_text_to_clipboard(url.clone(), cx);
                let _ = self.push_toast(
                    ToastRequest::new(ToastKind::Success, "Copied artifact link").with_body(url),
                    cx,
                );
            }
            ArtifactShareDispatch::PublishLocalHtml { raw_path } => {
                let cwd = self
                    .runtime
                    .controller()
                    .session(item.session_id)
                    .and_then(|session| session.working_directory.as_deref());
                let resolved_path = resolve_relative_artifact_path(&raw_path, cwd);
                match ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlFile(
                    resolved_path.clone(),
                )) {
                    Ok(resolved) => {
                        let open_path = match (resolved.root_dir(), resolved.entry_relative_path())
                        {
                            (Some(root), Some(entry)) => root.join(entry),
                            _ => PathBuf::from(&resolved_path),
                        };
                        let share_key = discovered_artifact_share_key(&item);
                        self.start_html_artifact_gist_share(share_key, open_path, item.title, cx);
                    }
                    Err(err) => {
                        let _ = self.push_toast(
                            ToastRequest::new(ToastKind::Error, "Share failed")
                                .with_body(err.to_string()),
                            cx,
                        );
                    }
                }
            }
            ArtifactShareDispatch::PublishRemoteHtml => {
                let Some((request, fallback_host)) =
                    self.remote_request_for_discovered_artifact(&item)
                else {
                    let _ = self.push_toast(
                        ToastRequest::new(ToastKind::Error, "Share failed")
                            .with_body("Could not resolve remote artifact location"),
                        cx,
                    );
                    return;
                };
                let (_host_config, resolved_request) = match resolve_remote_artifact_request(
                    &request,
                    fallback_host.as_deref(),
                    &self.remote_host_configs,
                ) {
                    Ok(resolved) => resolved,
                    Err(err) => {
                        let mut req = ToastRequest::new(ToastKind::Error, "Share failed")
                            .with_body(err.to_string());
                        if matches!(err, RemoteArtifactError::UnconfiguredHost { .. }) {
                            req = req.with_action(ToastActionButton::configure_settings());
                        }
                        let _ = self.push_toast(req, cx);
                        return;
                    }
                };
                let share_key = discovered_artifact_share_key(&item);
                if let Some(cached) =
                    lookup_cached_remote_artifact(&self.cached_remote_artifacts, &resolved_request)
                {
                    let local_path = cached.local_path.clone();
                    self.start_html_artifact_gist_share(share_key, local_path, item.title, cx);
                    return;
                }
                self.start_remote_html_artifact_gist_share(
                    share_key,
                    resolved_request,
                    item.title,
                    cx,
                );
            }
        }
    }

    /// Runs `gh gist create` on a Utility QoS background thread for a local HTML file, copying the preview link and clearing in-flight state on completion.
    pub(super) fn start_html_artifact_gist_share(
        &mut self,
        share_key: String,
        path: PathBuf,
        title: String,
        cx: &mut Context<Self>,
    ) {
        if self.sim_mode {
            let _ = self.push_toast(
                ToastRequest::new(ToastKind::Error, "Share unavailable")
                    .with_body("Secret Gist publishing is disabled in simulation mode"),
                cx,
            );
            return;
        }
        if !self.in_flight_artifact_shares.insert(share_key.clone()) {
            return;
        }
        self.notify_panels(
            PanelDirtyMask::RIGHT_DRAWER.union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
        cx.spawn(async move |this, cx| {
            let result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                publish_html_artifact_gist(&SystemGhRunner::new(), &path, &title)
                    .map_err(|err| err.to_string())
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                shell.finish_artifact_gist_share(&share_key, result, cx);
            });
        })
        .detach();
    }

    /// Pulls a remote SSH HTML artifact to the session cache and publishes it as a secret GitHub Gist off the UI thread.
    pub(super) fn start_remote_html_artifact_gist_share(
        &mut self,
        share_key: String,
        resolved_request: RemoteArtifactRequest,
        title: String,
        cx: &mut Context<Self>,
    ) {
        if self.sim_mode {
            let _ = self.push_toast(
                ToastRequest::new(ToastKind::Error, "Share unavailable")
                    .with_body("Secret Gist publishing is disabled in simulation mode"),
                cx,
            );
            return;
        }
        if let Err(err) = build_remote_artifact_fetch_command(&resolved_request) {
            let _ = self.push_toast(
                ToastRequest::new(ToastKind::Error, "Share failed").with_body(err.to_string()),
                cx,
            );
            return;
        }
        let cache = match self.ensure_remote_artifact_cache() {
            Ok(cache) => cache,
            Err(err) => {
                let _ = self.push_toast(
                    ToastRequest::new(ToastKind::Error, "Share failed").with_body(err.to_string()),
                    cx,
                );
                return;
            }
        };
        if !self.in_flight_artifact_shares.insert(share_key.clone()) {
            return;
        }
        self.notify_panels(
            PanelDirtyMask::RIGHT_DRAWER.union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
        let remote_host_configs = self.remote_host_configs.clone();
        let request_for_cache = resolved_request.clone();
        let cache_for_task = Arc::clone(&cache);
        cx.spawn(async move |this, cx| {
            let (fetched_artifact, publish_result) = spawn_on_qos_queue(
                ThreadQosClass::Utility,
                move || match fetch_remote_artifact(
                    &resolved_request,
                    &remote_host_configs,
                    &cache_for_task,
                ) {
                    Ok(fetched) => {
                        let publish = publish_html_artifact_gist(
                            &SystemGhRunner::new(),
                            &fetched.local_path,
                            &title,
                        )
                        .map_err(|err| err.to_string());
                        (Some(fetched), publish)
                    }
                    Err(err) => (None, Err(err.to_string())),
                },
            )
            .await;

            let _ = this.update(cx, |shell, cx| {
                if let Some(fetched) = fetched_artifact {
                    if shell.remote_artifact_cache.is_some() {
                        shell
                            .cached_remote_artifacts
                            .insert(request_for_cache, fetched);
                    } else {
                        cache.remove_fetch_dir(&fetched.fetch_dir);
                    }
                }
                shell.finish_artifact_gist_share(&share_key, publish_result, cx);
            });
        })
        .detach();
    }

    /// Clears in-flight share state, copies the preview URL on success, and surfaces the result toast.
    pub(super) fn finish_artifact_gist_share(
        &mut self,
        share_key: &str,
        result: Result<String, String>,
        cx: &mut Context<Self>,
    ) {
        self.in_flight_artifact_shares.remove(share_key);
        match result {
            Ok(preview_url) => {
                self.copy_text_to_clipboard(preview_url.clone(), cx);
                let _ = self.push_toast(
                    ToastRequest::new(ToastKind::Success, "Copied share link")
                        .with_body(preview_url),
                    cx,
                );
            }
            Err(err_message) => {
                let _ = self.push_toast(
                    ToastRequest::new(ToastKind::Error, "Share failed").with_body(err_message),
                    cx,
                );
            }
        }
        self.notify_panels(
            PanelDirtyMask::RIGHT_DRAWER.union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
    }

    /// Opens a chat-discovered HTML Artifact directly inside the Center Stage `WKWebView`
    /// (pulling remote-Host HTML artifacts to the local session cache first), falling back
    /// to external browser strictly for remote `http(s)://` URLs.
    pub(crate) fn open_discovered_artifact_in_center_stage(
        &mut self,
        item: DiscoveredArtifact,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_artifact_hover_preview_internal();
        if let Some((request, fallback_host)) = self.remote_request_for_discovered_artifact(&item) {
            let artifact_origin = (ArtifactPreviewKey::from_artifact(&item), item.last_seen_seq);
            self.start_remote_artifact_fetch(
                request,
                item.title,
                fallback_host.as_deref(),
                Some(artifact_origin),
                true,
                cx,
            );
            self.focus_center_terminal(window, cx);
            cx.notify();
            return;
        }
        match item.target {
            DiscoveredArtifactTarget::FilePath(path) => {
                let cwd = self
                    .runtime
                    .controller()
                    .session(item.session_id)
                    .and_then(|session| session.working_directory.as_deref());
                let resolved_path = resolve_relative_artifact_path(&path, cwd);
                self.remote_artifact_fetch.invalidate();
                match ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlFile(
                    resolved_path.clone(),
                )) {
                    Ok(resolved) => {
                        let open_path = match (resolved.root_dir(), resolved.entry_relative_path())
                        {
                            (Some(root), Some(entry)) => root.join(entry),
                            _ => PathBuf::from(&resolved_path),
                        };
                        self.artifact_panel.clear_error();
                        if let Err(err) = self
                            .center_webview
                            .open_local_artifact(open_path, item.title.clone())
                        {
                            let message = err.to_string();
                            self.artifact_panel.set_error(message.clone());
                            self.set_last_error("cockpit.artifacts", message);
                        } else {
                            self.sync_modal_webview_occlusion();
                            self.notify_panels(
                                PanelDirtyMask::SIDEBAR
                                    .union(PanelDirtyMask::TERMINAL)
                                    .union(PanelDirtyMask::SHELL_CHROME),
                                cx,
                            );
                        }
                    }
                    Err(ArtifactError::PathNotFound { .. }) => {
                        self.artifact_panel.clear_error();
                        self.prune_missing_discovered_artifact(
                            item.session_id,
                            &item.dedup_key,
                            Some(item.last_seen_seq),
                            None,
                            cx,
                        );
                    }
                    Err(err) => {
                        let message = err.to_string();
                        self.artifact_panel.set_error(message.clone());
                        self.set_last_error("cockpit.artifacts", message);
                    }
                }
            }
            DiscoveredArtifactTarget::Url(url) => {
                if is_safe_openable_url(&url) {
                    self.artifact_panel.clear_error();
                    cx.open_url(&url);
                }
            }
            DiscoveredArtifactTarget::RemotePull { .. } => {}
        }
        self.focus_center_terminal(window, cx);
        cx.notify();
    }

    /// Opens a chat-discovered HTML Artifact in the system browser, pulling remote-Host items over SSH `ControlPersist` (`#104`, `#133`, `#169`).
    pub(crate) fn open_discovered_artifact(
        &mut self,
        item: DiscoveredArtifact,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_artifact_hover_preview_internal();
        if let Some((request, fallback_host)) = self.remote_request_for_discovered_artifact(&item) {
            let artifact_origin = (ArtifactPreviewKey::from_artifact(&item), item.last_seen_seq);
            self.start_remote_artifact_fetch(
                request,
                item.title,
                fallback_host.as_deref(),
                Some(artifact_origin),
                false,
                cx,
            );
            self.focus_center_terminal(window, cx);
            cx.notify();
            return;
        }
        match item.target {
            DiscoveredArtifactTarget::FilePath(path) => {
                let cwd = self
                    .runtime
                    .controller()
                    .session(item.session_id)
                    .and_then(|session| session.working_directory.as_deref());
                let resolved_path = resolve_relative_artifact_path(&path, cwd);
                self.remote_artifact_fetch.invalidate();
                match ArtifactResolver::resolve_target(&ArtifactTarget::LocalHtmlFile(
                    resolved_path.clone(),
                )) {
                    Ok(resolved) => {
                        let open_path = match (resolved.root_dir(), resolved.entry_relative_path())
                        {
                            (Some(root), Some(entry)) => {
                                root.join(entry).to_string_lossy().into_owned()
                            }
                            _ => resolved_path,
                        };
                        self.artifact_panel.clear_error();
                        self.open_local_path_in_system_with_banner(&open_path, true, cx);
                    }
                    Err(ArtifactError::PathNotFound { .. }) => {
                        self.artifact_panel.clear_error();
                        self.prune_missing_discovered_artifact(
                            item.session_id,
                            &item.dedup_key,
                            Some(item.last_seen_seq),
                            None,
                            cx,
                        );
                    }
                    Err(err) => {
                        let message = err.to_string();
                        self.artifact_panel.set_error(message.clone());
                        self.set_last_error("cockpit.artifacts", message);
                    }
                }
            }
            DiscoveredArtifactTarget::Url(url) => {
                if is_safe_openable_url(&url) {
                    self.artifact_panel.clear_error();
                    cx.open_url(&url);
                }
            }
            DiscoveredArtifactTarget::RemotePull { .. } => {}
        }
        self.focus_center_terminal(window, cx);
        cx.notify();
    }

    /// Expands `~/` on a local HTML artifact path and opens it in the system browser, surfacing any error in both `last_error` and the Artifacts tab banner.
    pub(super) fn open_local_artifact_path_in_browser(
        &mut self,
        resolved_path: &str,
        cx: &mut Context<Self>,
    ) {
        self.remote_artifact_fetch.invalidate();
        match expand_tilde_path(resolved_path) {
            Ok(expanded) => {
                self.artifact_panel.clear_error();
                self.open_local_path_in_system_with_banner(&expanded.to_string_lossy(), true, cx);
            }
            Err(err) => {
                let message = err.to_string();
                self.artifact_panel.set_error(message.clone());
                self.set_last_error("cockpit.artifacts", message);
            }
        }
    }

    /// Validates allowlist (with optional originating Session fallback) and remote path upfront (`PROG-064`),
    /// then pulls the remote HTML artifact over SSH into the persistent session cache and opens it in the system browser.
    ///
    /// Retains every successful `fetch-<id>` directory inside `RemoteArtifactCache` until app quit
    /// so previously opened browser tabs remain readable and refreshable across multiple opens.
    pub(super) fn start_remote_artifact_fetch(
        &mut self,
        request: RemoteArtifactRequest,
        display_title: String,
        fallback_host: Option<&str>,
        artifact_origin: Option<(ArtifactPreviewKey, u64)>,
        open_in_center_stage: bool,
        cx: &mut Context<Self>,
    ) {
        let (host_config, resolved_request) = match resolve_remote_artifact_request(
            &request,
            fallback_host,
            &self.remote_host_configs,
        ) {
            Ok(resolved) => resolved,
            Err(err) => {
                self.remote_artifact_fetch.invalidate();
                self.artifact_panel.set_remote_error(&err);
                let mut req = ToastRequest::new(ToastKind::Error, "Remote Host error")
                    .with_body(err.to_string())
                    .with_dedupe_key(format!("remote-artifact-error:{err}"));
                if self.artifact_panel.show_configure_hosts() {
                    req = req.with_action(ToastActionButton::configure_settings());
                }
                let _ = self.push_toast(req, cx);
                return;
            }
        };
        if let Err(err) = build_remote_artifact_fetch_command(&resolved_request) {
            self.remote_artifact_fetch.invalidate();
            self.artifact_panel.set_remote_error(&err);
            return;
        }
        let loading_label = format!(
            "Pulling '{display_title}' from {}…",
            host_config.id.as_str()
        );

        let cache = match self.ensure_remote_artifact_cache() {
            Ok(cache) => cache,
            Err(err) => {
                self.remote_artifact_fetch.invalidate();
                self.artifact_panel.set_remote_error(&err);
                return;
            }
        };

        let generation = self.remote_artifact_fetch.begin_fetch(loading_label);
        self.artifact_panel.clear_error();
        let remote_host_configs = self.remote_host_configs.clone();
        let cache_for_task = Arc::clone(&cache);
        let request_for_cache = resolved_request.clone();
        let title_for_center = display_title;

        cx.spawn(async move |this, cx| {
            let fetch_result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                fetch_remote_artifact(&resolved_request, &remote_host_configs, &cache_for_task)
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                let is_current = shell.remote_artifact_fetch.finish_if_current(generation);
                if !is_current {
                    if let Ok(fetched) = &fetch_result {
                        cache.remove_fetch_dir(&fetched.fetch_dir);
                    } else if matches!(
                        fetch_result,
                        Err(RemoteArtifactError::RemoteNotFound { .. })
                    ) && let Some((key, expected_seq)) = artifact_origin
                    {
                        shell.prune_missing_discovered_artifact(
                            key.session_id,
                            &key.dedup_key,
                            Some(expected_seq),
                            Some(&request_for_cache),
                            cx,
                        );
                    }
                    return;
                }
                match fetch_result {
                    Ok(fetched) => {
                        if shell.remote_artifact_cache.is_some() {
                            shell
                                .cached_remote_artifacts
                                .insert(request_for_cache, fetched.clone());
                        }
                        shell.artifact_panel.clear_error();
                        if open_in_center_stage {
                            if let Err(err) = shell
                                .center_webview
                                .open_local_artifact(fetched.local_path.clone(), title_for_center)
                            {
                                let message = err.to_string();
                                shell.artifact_panel.set_error(message.clone());
                                shell.set_last_error("cockpit.artifacts", message);
                            } else {
                                shell.sync_modal_webview_occlusion();
                                shell.notify_panels(
                                    PanelDirtyMask::SIDEBAR
                                        .union(PanelDirtyMask::TERMINAL)
                                        .union(PanelDirtyMask::SHELL_CHROME),
                                    cx,
                                );
                            }
                        } else {
                            shell.open_local_path_in_system_with_banner(
                                &fetched.local_path.to_string_lossy(),
                                true,
                                cx,
                            );
                        }
                    }
                    Err(err) => {
                        if matches!(err, RemoteArtifactError::RemoteNotFound { .. })
                            && let Some((key, expected_seq)) = artifact_origin
                        {
                            shell.artifact_panel.clear_error();
                            shell.prune_missing_discovered_artifact(
                                key.session_id,
                                &key.dedup_key,
                                Some(expected_seq),
                                Some(&request_for_cache),
                                cx,
                            );
                        } else {
                            shell.artifact_panel.set_remote_error(&err);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens a terminal right-click smart HTML path or `file://` HTML target in the system browser (pulling over SSH when on a remote Host).
    pub(crate) fn open_smart_target_in_browser(
        &mut self,
        target: SmartCopyTarget,
        cx: &mut Context<Self>,
    ) {
        match target {
            SmartCopyTarget::Url(url) => {
                if let Some(path) = file_url_to_html_path(&url) {
                    self.open_terminal_path_in_browser(&path, cx);
                } else if is_safe_openable_url(&url) {
                    cx.open_url(&url);
                }
            }
            SmartCopyTarget::Path(raw_path) => {
                self.open_terminal_path_in_browser(&raw_path, cx);
            }
        }
        cx.notify();
    }

    /// Resolves a terminal-selected HTML file path against the active Session's Host and working directory before opening in the system browser.
    pub(super) fn open_terminal_path_in_browser(&mut self, raw_path: &str, cx: &mut Context<Self>) {
        let local_host_id = self.runtime.local_host_id().clone();
        let active_session = self
            .runtime
            .controller()
            .active_session_id()
            .and_then(|id| self.runtime.controller().session(id))
            .map(|session| (session.host_id.clone(), session.working_directory.clone()));
        let (session_host_id, cwd) =
            active_session.unwrap_or_else(|| (local_host_id.clone(), None));
        let normalized =
            normalize_html_artifact_path(raw_path).unwrap_or_else(|| raw_path.trim().to_string());
        let resolved_path = resolve_relative_artifact_path(&normalized, cwd.as_deref());
        if session_host_id != local_host_id {
            let host = session_host_id.as_str().to_string();
            let display_title = Path::new(&resolved_path)
                .file_stem()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .map_or_else(|| resolved_path.clone(), ToOwned::to_owned);
            let _ = self.ensure_artifact_panel_open(cx);
            self.start_remote_artifact_fetch(
                RemoteArtifactRequest::RemoteFile {
                    host,
                    remote_path: resolved_path,
                },
                display_title,
                None,
                None,
                false,
                cx,
            );
            return;
        }
        self.open_local_artifact_path_in_browser(&resolved_path, cx);
    }

    /// Ensures the unified right drawer is open on the `Artifacts` tab before loading content.
    ///
    /// Returns immediately without firing drawer side-effects when `PanelSlot::Artifact` is already
    /// visible so `Auto-open` never interrupts an active resize drag or open Buddy picker.
    pub(super) fn ensure_artifact_panel_open(&mut self, cx: &mut Context<Self>) -> bool {
        if self
            .runtime
            .controller()
            .is_panel_visible(PanelSlot::Artifact)
        {
            return true;
        }
        if let Err(err) = self.runtime.set_panel_visible(PanelSlot::Artifact, true) {
            self.set_last_error("cockpit.artifacts", err.to_string());
            return false;
        }
        self.sync_right_drawer_side_effects(cx);
        true
    }

    /// Toggles the collapsible Global Context Artifacts section for `session_id` with 0 Hz idle preserved (`#513`, `#680`).
    pub(crate) fn toggle_artifact_session_section(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        let controller = self.runtime.controller();
        let active_id = controller.active_session_id();
        let (collapse_session_id, workspace_session_ids, is_active) =
            if let Some(folder_id) = controller
                .session(session_id)
                .and_then(|session| session.folder_id.as_deref())
            {
                let members: Vec<SessionId> = controller
                    .sessions()
                    .iter()
                    .filter(|session| session.folder_id.as_deref() == Some(folder_id))
                    .map(|session| session.id)
                    .collect();
                let lead = members.first().copied().unwrap_or(session_id);
                let active_in_folder = active_id.is_some_and(|id| members.contains(&id));
                (lead, members, active_in_folder)
            } else {
                (session_id, vec![session_id], active_id == Some(session_id))
            };
        self.toggle_artifact_workspace_section(
            collapse_session_id,
            is_active,
            workspace_session_ids,
            cx,
        );
    }

    /// Toggles a workspace-grouped collapsible section in the Artifacts drawer (`#680`).
    pub(crate) fn toggle_artifact_workspace_section(
        &mut self,
        collapse_session_id: SessionId,
        default_expanded: bool,
        workspace_session_ids: Vec<SessionId>,
        cx: &mut Context<Self>,
    ) {
        let expanded = self
            .artifact_section_collapse
            .toggle(collapse_session_id, default_expanded);
        if !expanded
            && self
                .artifact_hover_preview
                .active_preview()
                .is_some_and(|active| workspace_session_ids.contains(&active.key.session_id))
        {
            self.dismiss_artifact_hover_preview_internal();
        }
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
    }
}
