use super::*;

/// Owned snapshot of one local or remote directory passed into background git repository discovery.
pub(super) struct RepoDiscoveryTarget {
    /// Owning Host identifier used to scope `dir_repo_cache` entries and remote SSH probes.
    pub(super) host_id: HostId,
    /// Host transport kind (`Local` or `RemoteSsh`) selecting local git vs SSH ControlPersist probing.
    pub(super) host_kind: HostKind,
    /// Optional parsed `[[hosts]]` SSH settings required to reuse the ControlPersist socket on remote Hosts.
    pub(super) remote_config: Option<RemoteHostConfig>,
    /// Decoded, trailing-slash-normalized filesystem path to probe on `host_id`.
    pub(super) normalized_dir: String,
}

/// Resolves a single local or remote directory target consistently (`[repos]` config before git/SSH) on a `Utility` queue.
///
/// When a local session reports an OSC 7 path that does not exist locally (such as manual `ssh mini`
/// inside a local PTY), falls back to probing configured remote SSH hosts.
pub(super) fn probe_repo_for_target(
    target: &RepoDiscoveryTarget,
    repo_paths: &BTreeMap<RepoSlug, String>,
    fallback_remote_hosts: &[(String, Option<RemoteHostConfig>)],
) -> Result<Option<(RepoSlug, Option<String>)>, CoreError> {
    if let Some(configured) = match_configured_repo_for_dir(&target.normalized_dir, repo_paths) {
        let local_root = match target.host_kind {
            HostKind::Local => discover_git_repo_from_dir(&target.normalized_dir)
                .filter(|(slug, _)| slug == &configured)
                .map(|(_, root)| root),
            HostKind::RemoteSsh { .. } => None,
        };
        return Ok(Some((configured, local_root)));
    }

    match &target.host_kind {
        HostKind::Local => {
            if let Some((slug, root)) = discover_git_repo_from_dir(&target.normalized_dir) {
                return Ok(Some((slug, Some(root))));
            }
            if !Path::new(&target.normalized_dir).exists() && !fallback_remote_hosts.is_empty() {
                return probe_fallback_remote_hosts(
                    &target.normalized_dir,
                    fallback_remote_hosts,
                    discover_remote_git_repo_from_dir,
                )
                .map(|opt_slug| opt_slug.map(|slug| (slug, None)));
            }
            Ok(None)
        }
        HostKind::RemoteSsh { alias } => discover_remote_git_repo_from_dir(
            alias,
            target.remote_config.as_ref(),
            &target.normalized_dir,
        )
        .map(|opt_slug| opt_slug.map(|slug| (slug, None))),
    }
}

/// Probes configured remote SSH hosts in order until one resolves `normalized_dir` to a GitHub repo slug.
/// Returns `Err` only if every host failed with a transport error (preventing negative-cache poisoning).
pub(super) fn probe_fallback_remote_hosts<F>(
    normalized_dir: &str,
    fallback_remote_hosts: &[(String, Option<RemoteHostConfig>)],
    mut probe_remote: F,
) -> Result<Option<RepoSlug>, CoreError>
where
    F: FnMut(&str, Option<&RemoteHostConfig>, &str) -> Result<Option<RepoSlug>, CoreError>,
{
    let mut last_err = None;
    let mut any_succeeded = false;
    for (alias, remote_config) in fallback_remote_hosts {
        match probe_remote(alias, remote_config.as_ref(), normalized_dir) {
            Ok(Some(slug)) => return Ok(Some(slug)),
            Ok(None) => any_succeeded = true,
            Err(err) => last_err = Some(err),
        }
    }
    if !any_succeeded && let Some(err) = last_err {
        return Err(err);
    }
    Ok(None)
}

impl CockpitShell {
    /// Returns `true` while the right-hand drawer is open on the `Tickets` tab (not overridden by Helper/WASM) or the built-in Kanban WebView Session is active.
    pub(super) fn is_tickets_visible(&self) -> bool {
        is_tickets_drawer_visible(
            self.runtime
                .controller()
                .is_panel_visible(PanelSlot::Tickets),
            self.active_context_override.is_none(),
            is_built_in_surface_active(self.runtime.controller(), MuxBuiltInSurface::Kanban),
        )
    }

    /// Emits deduplicated `Success` toasts + Bell for Tickets that disappeared from `repo`'s open list after a prior sync.
    pub(super) fn notify_completed_tickets_for_repo(
        &mut self,
        repo: &RepoSlug,
        fresh_open_tickets: &[TicketRecord],
        now_ms: u64,
    ) -> bool {
        if !self.tickets.repo_last_synced_ms.contains_key(repo) {
            return false;
        }
        let completed = detect_completed_tickets(&self.tickets.records, repo, fresh_open_tickets);
        let mut shown_any = false;
        for (ticket_id, number, title) in completed {
            let request =
                ToastRequest::new(ToastKind::Success, format!("Ticket #{number} completed"))
                    .with_body(title)
                    .with_dedupe_key(format!("ticket-done:{ticket_id}"));
            if self
                .toasts
                .push(
                    request,
                    &self.app_settings.notifications,
                    now_ms,
                    &mut self.bell_player,
                )
                .shown
            {
                shown_any = true;
            }
        }
        shown_any
    }

    /// Switches the unified right drawer to the `Tickets` tab without hiding the drawer (`Cmd+Shift+T`).
    pub(crate) fn toggle_tickets_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_context_override = None;
        match self.runtime.set_panel_visible(PanelSlot::Tickets, true) {
            Ok(_) => {
                self.last_error = None;
                self.sync_right_drawer_side_effects(cx);
                self.focus_center_terminal(window, cx);
            }
            Err(err) => {
                self.set_last_error("cockpit.tickets", err.to_string());
            }
        }
        cx.notify();
    }

    /// Applies a `TicketFilter` to `self.tickets`, refreshing the active repo when `CurrentRepo` is selected (`RULE-027`).
    pub(super) fn apply_ticket_filter(&mut self, filter: TicketFilter, cx: &mut Context<Self>) {
        let switched_to_current_repo =
            filter == TicketFilter::CurrentRepo && self.tickets.filter != TicketFilter::CurrentRepo;
        self.tickets.filter = filter;
        if filter == TicketFilter::CurrentRepo {
            self.refresh_active_session_cwd_and_repo(switched_to_current_repo, cx);
        } else {
            self.tickets.rebuild_grouped(self.runtime.controller());
            let active_key = self.active_session_lookup_key();
            self.tickets.update_loading_flag(active_key.as_ref());
            self.reschedule_deadline_timer(cx);
        }
        let _ = self.push_built_in_webview_snapshot_if_active(false);
    }

    /// Dismisses any transient coordinated-Dispatch status notice banner inside the Tickets UI.
    pub(crate) fn dismiss_ticket_dispatch_notice(&mut self, cx: &mut Context<Self>) {
        if self.tickets.dispatch_notice.take().is_some() {
            let _ = self.push_built_in_webview_snapshot_if_active(false);
            cx.notify();
        }
    }

    /// Sends a coordinated `/ticket-runbook` sub-agent dispatch prompt into the currently active driver Session
    /// via bracketed paste followed by a separate delayed `\r` submit write, without overwriting `linked_ticket_id`.
    #[expect(
        dead_code,
        reason = "Retained intact while Tickets UI Dispatch buttons are removed (#174)"
    )]
    pub(crate) fn dispatch_ticket_to_active_session(
        &mut self,
        record: TicketRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active_session_id) = self.runtime.controller().active_session_id() else {
            self.tickets.dispatch_notice = Some(format!(
                "Open a Session first to dispatch #{}",
                record.number
            ));
            cx.notify();
            return;
        };

        if !self
            .in_flight_coordinated_dispatches
            .insert(active_session_id)
        {
            self.tickets.dispatch_notice = Some(format!(
                "Dispatch already submitting to active Session; retry #{} in a moment",
                record.number
            ));
            cx.notify();
            return;
        }

        let prompt = build_ticket_dispatch_prompt(&record);
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        if let Err(err) = self
            .runtime
            .send_paste_to_session(active_session_id, &prompt)
        {
            self.in_flight_coordinated_dispatches
                .remove(&active_session_id);
            self.tickets.dispatch_notice = Some(format!(
                "Failed to dispatch #{} to active Session: {err}",
                record.number
            ));
            cx.notify();
            return;
        }

        self.tickets.dispatch_notice = None;
        self.center_terminal_pane.update(cx, |pane, _| {
            pane.snapshot_dirty = true;
            pane.selection.clear();
        });
        self.close_ticket_detail(window, cx);
        self.close_tickets_kanban(window, cx);
        self.focus_center_terminal(window, cx);
        self.reschedule_deadline_timer_if_sooner(cx);

        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(COORDINATED_DISPATCH_SUBMIT_DELAY)
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell
                    .in_flight_coordinated_dispatches
                    .remove(&active_session_id);
                if shell
                    .runtime
                    .controller()
                    .session(active_session_id)
                    .is_none()
                {
                    return;
                }
                shell.runtime.set_timestamp_ms(shell.elapsed_ms());
                match shell.runtime.send_raw_input(active_session_id, b"\r") {
                    Ok(()) => {
                        shell.mark_pane_snapshot_dirty(TerminalPaneRole::Center, cx);
                        shell.reschedule_deadline_timer_if_sooner(cx);
                        cx.notify();
                    }
                    Err(err) => {
                        shell.tickets.dispatch_notice = Some(format!(
                            "Failed to submit dispatch for #{}: {err}",
                            record.number
                        ));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Focuses the live Session linked to `ticket_id`, surfacing any lookup error in the Tickets Panel banner.
    pub(crate) fn focus_ticket_by_id(
        &mut self,
        ticket_id: &TicketId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_active = self.runtime.controller().active_session_id();
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        match self.runtime.focus_ticket_session(ticket_id) {
            Ok(target_id) => {
                self.tickets.status_error = None;
                self.finish_session_focus_change(
                    previous_active != Some(target_id),
                    Some(window),
                    true,
                    cx,
                );
            }
            Err(err) => {
                self.tickets.status_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// Opens the Enter-to-go Dispatch launcher for `ticket`, or focuses its existing Session if already linked so Tickets are never dispatched twice.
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
        if self
            .runtime
            .controller()
            .linked_sessions_by_ticket()
            .contains_key(&ticket.id)
        {
            self.focus_ticket_by_id(&ticket.id, window, cx);
            return;
        }
        self.dismiss_transient_overlays(cx);
        self.tickets
            .open_dispatch_launcher(ticket, self.runtime.controller());
        self.focus_center_terminal(window, cx);
        cx.notify();
    }

    /// Closes the Dispatch launcher and invalidates any in-flight worktree launch task.
    pub(crate) fn cancel_ticket_dispatch(&mut self, cx: &mut Context<Self>) {
        self.tickets.cancel_dispatch();
        cx.notify();
    }

    /// Updates the Dispatch launcher's selected Host, re-resolves its checkout root, and recomputes the preview.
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
            launcher.recompute_preview(&self.tickets.config.agents);
            cx.notify();
        }
    }

    /// Updates the Dispatch launcher's selected agent CLI command and recomputes the preview.
    pub(crate) fn select_dispatch_agent(&mut self, agent: String, cx: &mut Context<Self>) {
        if let Some(launcher) = &mut self.tickets.dispatch_launcher {
            if launcher.launching {
                return;
            }
            launcher.selected_agent = agent;
            launcher.error = None;
            launcher.recompute_preview(&self.tickets.config.agents);
            cx.notify();
        }
    }

    /// Triggers a single stale (>60s) Ticket refresh when Tickets is visible, focused, idle, and healthy (paused on errors).
    pub(super) fn maybe_auto_refresh_stale_tickets(&mut self, cx: &mut Context<Self>) {
        if self.sim_mode {
            return;
        }
        let has_discovery_targets = !self.collect_discovery_targets().is_empty();
        if !should_auto_refresh_stale_tickets(&StaleTicketsAutoRefreshInput {
            window_is_active: self.window_is_active,
            tickets_visible: self.is_tickets_visible(),
            refresh_in_flight: self.tickets.refresh_in_flight,
            has_in_flight_repo_fetches: !self.tickets.in_flight_repo_fetches.is_empty(),
            has_status_error: self.tickets.status_error.is_some(),
            has_watched_repos: self.tickets.has_watched_repos(),
            has_discovery_targets,
            effective_filter: self.tickets.effective_filter(),
            has_current_repo: self.tickets.current_repo.is_some(),
            last_synced_at_ms: self.tickets.effective_last_synced_at_ms(),
            now_ms: self.elapsed_ms(),
        }) {
            return;
        }
        self.refresh_tickets(cx);
    }

    /// Runs a staged progressive discovery + per-repo `TicketSource::list_open` sweep inside the owned `Task<()>`,
    /// merging each repo as it completes and cleanly cancelling remaining queued repos when superseded.
    pub(crate) fn refresh_tickets(&mut self, cx: &mut Context<Self>) {
        if self.sim_mode {
            return;
        }
        self.tickets.refresh_sweep_generation =
            self.tickets.refresh_sweep_generation.wrapping_add(1);
        let sweep_generation = self.tickets.refresh_sweep_generation;
        let discovery_targets = self.collect_discovery_targets();
        let repo_paths = self.tickets.config.repo_paths.clone();
        let initial_watched = self.tickets.watched_repos();
        self.tickets.refreshing_repos.clear();
        self.tickets.status_error = None;

        if discovery_targets.is_empty() && initial_watched.is_empty() {
            self.tickets.refresh_task = None;
            self.tickets.refresh_in_flight = false;
            let active_key = self.active_session_lookup_key();
            self.tickets.update_loading_flag(active_key.as_ref());
            self.reschedule_deadline_timer(cx);
            cx.notify();
            return;
        }

        let mut repo_generations: HashMap<RepoSlug, u64> =
            HashMap::with_capacity(initial_watched.len());
        for repo in &initial_watched {
            self.tickets.refreshing_repos.insert(repo.clone());
            let generation = self.tickets.bump_repo_fetch_generation(repo);
            repo_generations.insert(repo.clone(), generation);
        }
        let source = self.tickets.source.clone();

        self.tickets.refresh_in_flight = true;
        self.tickets.sync_phase = if !discovery_targets.is_empty() {
            TicketSyncPhase::DiscoveringRepos {
                target_count: discovery_targets.len(),
            }
        } else {
            TicketSyncPhase::SyncingRepos {
                completed: 0,
                total: initial_watched.len(),
                current_repo: initial_watched.first().cloned(),
            }
        };
        let active_key = self.active_session_lookup_key();
        self.tickets.update_loading_flag(active_key.as_ref());
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();

        let fallback_remote_hosts = self.configured_remote_ssh_hosts();
        let task = cx.spawn(async move |this, cx| {
            let discovery_result = if discovery_targets.is_empty() {
                (BTreeMap::new(), BTreeSet::new(), Vec::new())
            } else {
                spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                    let mut newly_discovered_local_paths: BTreeMap<RepoSlug, String> =
                        BTreeMap::new();
                    let mut newly_discovered_repos: BTreeSet<RepoSlug> = BTreeSet::new();
                    let mut dir_cache_updates: Vec<((HostId, String), Option<RepoSlug>)> =
                        Vec::new();
                    let mut failed_remote_hosts: HashSet<HostId> = HashSet::new();

                    for target in discovery_targets {
                        if matches!(target.host_kind, HostKind::RemoteSsh { .. })
                            && failed_remote_hosts.contains(&target.host_id)
                        {
                            continue;
                        }
                        match probe_repo_for_target(&target, &repo_paths, &fallback_remote_hosts) {
                            Ok(Some((slug, maybe_local_root))) => {
                                if let Some(root) = maybe_local_root {
                                    newly_discovered_local_paths
                                        .entry(slug.clone())
                                        .or_insert(root);
                                }
                                newly_discovered_repos.insert(slug.clone());
                                dir_cache_updates
                                    .push(((target.host_id, target.normalized_dir), Some(slug)));
                            }
                            Ok(None) => {
                                dir_cache_updates
                                    .push(((target.host_id, target.normalized_dir), None));
                            }
                            Err(err) => {
                                eprintln!(
                                    "owo-mux remote repo probe ({}:{}) failed: {err}",
                                    target.host_id, target.normalized_dir
                                );
                                failed_remote_hosts.insert(target.host_id);
                            }
                        }
                    }

                    (
                        newly_discovered_local_paths,
                        newly_discovered_repos,
                        dir_cache_updates,
                    )
                })
                .await
            };

            let stage_two_plan = this.update(cx, |shell, cx| {
                if shell.tickets.refresh_sweep_generation != sweep_generation {
                    return None;
                }
                let (newly_discovered_local_paths, newly_discovered_repos, dir_cache_updates) =
                    discovery_result;
                for (slug, root) in newly_discovered_local_paths {
                    shell
                        .tickets
                        .local_discovered_repo_paths
                        .entry(slug)
                        .or_insert(root);
                }
                shell
                    .tickets
                    .discovered_repos
                    .extend(newly_discovered_repos);
                for (key, slug) in dir_cache_updates {
                    shell.tickets.dir_repo_cache.insert(key, slug);
                }

                let watched_repos = shell.tickets.watched_repos();
                for repo in &watched_repos {
                    shell.tickets.refreshing_repos.insert(repo.clone());
                    repo_generations
                        .entry(repo.clone())
                        .or_insert_with(|| shell.tickets.bump_repo_fetch_generation(repo));
                }

                if !watched_repos.is_empty() {
                    shell.tickets.sync_phase = TicketSyncPhase::SyncingRepos {
                        completed: 0,
                        total: watched_repos.len(),
                        current_repo: watched_repos.first().cloned(),
                    };
                    shell.sync_active_session_repo_inner(false, false, cx);
                    let active_key = shell.active_session_lookup_key();
                    shell.tickets.update_loading_flag(active_key.as_ref());
                    shell.reschedule_deadline_timer_if_sooner(cx);
                    cx.notify();
                }
                Some((watched_repos, repo_generations))
            });

            let Ok(Some((watched_repos, repo_generations))) = stage_two_plan else {
                return;
            };

            let total_repos = watched_repos.len();
            let mut errors = Vec::new();
            for (index, repo) in watched_repos.iter().enumerate() {
                let fetch_source = source.clone();
                let fetch_repo = repo.clone();
                let repo_result = spawn_future_on_qos_queue(ThreadQosClass::Utility, async move {
                    fetch_source.list_open(&fetch_repo).await
                })
                .await;

                let next_repo = watched_repos.get(index + 1).cloned();
                let expected_gen = repo_generations.get(repo).copied();
                let should_continue = this.update(cx, |shell, cx| {
                    if shell.tickets.refresh_sweep_generation != sweep_generation {
                        return false;
                    }
                    let is_stale = expected_gen.is_some_and(|expected| {
                        shell.tickets.repo_fetch_generations.get(repo).copied() != Some(expected)
                    });
                    match repo_result {
                        Ok(open_tickets) => {
                            if !is_stale {
                                let now_ms = shell.elapsed_ms();
                                if shell.notify_completed_tickets_for_repo(
                                    repo,
                                    &open_tickets,
                                    now_ms,
                                ) {
                                    shell.reschedule_deadline_timer_if_sooner(cx);
                                }
                                shell.tickets.record_repo_synced(repo, now_ms);
                                merge_repo_ticket_records(
                                    &mut shell.tickets.records,
                                    repo,
                                    open_tickets,
                                );
                                shell.sync_tickets_to_controller();
                            }
                            shell.tickets.refreshing_repos.remove(repo);
                        }
                        Err(err) => {
                            if !is_stale {
                                errors.push(err.to_string());
                            }
                        }
                    }
                    if let Some(upcoming_repo) = next_repo {
                        shell.tickets.sync_phase = TicketSyncPhase::SyncingRepos {
                            completed: index + 1,
                            total: total_repos,
                            current_repo: Some(upcoming_repo),
                        };
                    }
                    let _ = shell.push_built_in_webview_snapshot_if_active(false);
                    cx.notify();
                    true
                });
                if !matches!(should_continue, Ok(true)) {
                    return;
                }
            }

            let combined_error = if errors.is_empty() {
                None
            } else {
                Some(errors.join(" | "))
            };
            let _ = this.update(cx, |shell, cx| {
                if shell.tickets.refresh_sweep_generation != sweep_generation {
                    return;
                }
                shell.tickets.refresh_in_flight = false;
                shell.tickets.refreshing_repos.clear();
                shell.tickets.status_error = combined_error;
                // Do not auto-retry repos/probes immediately after a refresh pass (prevents retry storms on failure).
                shell.sync_active_session_repo_inner(false, false, cx);
                shell.sync_tickets_to_controller();
                let active_key = shell.active_session_lookup_key();
                shell.tickets.update_loading_flag(active_key.as_ref());
                shell.reschedule_deadline_timer(cx);
                let _ = shell.push_built_in_webview_snapshot_if_active(false);
                cx.notify();
            });
        });

        self.tickets.refresh_task = Some(task);
        let _ = self.push_built_in_webview_snapshot_if_active(false);
    }

    /// Starts background worktree creation for the open Dispatch launcher, then spawns, links, and claims the Session on completion.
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

        if self.in_flight_dispatches.contains(&plan.ticket_id) {
            launcher.error = Some(format!(
                "Ticket {} already has a dispatch in progress",
                plan.ticket_id
            ));
            cx.notify();
            return;
        }
        launcher.launching = true;
        launcher.error = None;
        self.in_flight_dispatches.insert(plan.ticket_id.clone());
        let tracked_ticket_id = plan.ticket_id.clone();
        self.tickets.dispatch_generation = self.tickets.dispatch_generation.wrapping_add(1);
        let dispatch_generation = self.tickets.dispatch_generation;
        self.focus_center_terminal(window, cx);
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            let background_plan = plan.clone();
            let background_host = host.clone();
            let worktree_result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                prepare_worktree_for_host(&background_plan, &background_host)
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                shell.in_flight_dispatches.remove(&tracked_ticket_id);
                if shell.tickets.dispatch_generation != dispatch_generation {
                    return;
                }
                match worktree_result {
                    Ok(_) => {
                        if let Err(err) = shell.finish_dispatched_session(&plan, &host, cx)
                            && let Some(active_launcher) = &mut shell.tickets.dispatch_launcher
                            && active_launcher.ticket.id == plan.ticket_id
                        {
                            active_launcher.launching = false;
                            active_launcher.error = Some(err.to_string());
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

    /// Collects configured remote SSH hosts `(ssh_alias, remote_config)` for fallback repo discovery
    /// when a local session's OSC 7 cwd points at a remote path (e.g. manual `ssh mini` inside a local PTY).
    pub(super) fn configured_remote_ssh_hosts(&self) -> Vec<(String, Option<RemoteHostConfig>)> {
        self.runtime
            .controller()
            .hosts()
            .iter()
            .filter_map(|host| match &host.kind {
                HostKind::RemoteSsh { alias } => Some((
                    alias.clone(),
                    self.remote_host_configs.get(&host.id).cloned(),
                )),
                HostKind::Local => None,
            })
            .collect()
    }

    /// Collects deduplicated `(HostId, normalized_dir)` targets from the local process cwd and all open Sessions for background repo discovery.
    pub(super) fn collect_discovery_targets(&self) -> Vec<RepoDiscoveryTarget> {
        let controller = self.runtime.controller();
        let mut seen: HashSet<(HostId, String)> = HashSet::new();
        let mut targets = Vec::new();
        let local_host_id = self.runtime.local_host_id().clone();

        if let Ok(cwd) = std::env::current_dir()
            && let Some(cwd_str) = cwd.to_str()
            && let Some(normalized_dir) = decode_working_directory_path(cwd_str)
            && seen.insert((local_host_id.clone(), normalized_dir.clone()))
        {
            targets.push(RepoDiscoveryTarget {
                host_id: local_host_id,
                host_kind: HostKind::Local,
                remote_config: None,
                normalized_dir,
            });
        }

        for session in controller.sessions() {
            let Some(host) = controller
                .hosts()
                .iter()
                .find(|candidate| candidate.id == session.host_id)
            else {
                continue;
            };
            let Some(raw_dir) = session.working_directory.as_deref() else {
                continue;
            };
            let Some(normalized_dir) = decode_working_directory_path(raw_dir) else {
                continue;
            };
            if !seen.insert((host.id.clone(), normalized_dir.clone())) {
                continue;
            }
            targets.push(RepoDiscoveryTarget {
                host_id: host.id.clone(),
                host_kind: host.kind.clone(),
                remote_config: self.remote_host_configs.get(&host.id).cloned(),
                normalized_dir,
            });
        }
        targets
    }

    /// Returns the `(HostId, normalized_dir)` cache key for the currently active Session, if it has a valid working directory.
    pub(super) fn active_session_lookup_key(&self) -> Option<(HostId, String)> {
        let controller = self.runtime.controller();
        let active_id = controller.active_session_id()?;
        let session = controller.session(active_id)?;
        let normalized_dir = session
            .working_directory
            .as_deref()
            .and_then(decode_working_directory_path)?;
        Some((session.host_id.clone(), normalized_dir))
    }

    /// Captures the active Session's `(SessionId, HostId, normalized_dir)` tuple for cwd change detection.
    pub(super) fn active_session_cwd_snapshot(
        &self,
    ) -> Option<(SessionId, HostId, Option<String>)> {
        let controller = self.runtime.controller();
        let active_id = controller.active_session_id()?;
        let session = controller.session(active_id)?;
        let normalized_dir = session
            .working_directory
            .as_deref()
            .and_then(decode_working_directory_path);
        Some((active_id, session.host_id.clone(), normalized_dir))
    }

    /// Re-runs `sync_active_session_repo` only when the active Session or its working directory has changed; returns `true` if synced.
    pub(super) fn sync_active_session_repo_if_cwd_changed(
        &mut self,
        cx: &mut Context<Self>,
    ) -> bool {
        // Fast borrowed comparison avoids per-tick heap allocations during burst polling.
        let controller = self.runtime.controller();
        let active_borrowed = controller
            .active_session_id()
            .and_then(|active_id| controller.session(active_id))
            .map(|session| {
                (
                    session.id,
                    &session.host_id,
                    session.working_directory.as_deref(),
                )
            });
        let unchanged = match (&self.last_active_session_cwd, active_borrowed) {
            (None, None) => true,
            (Some((last_id, last_host, last_dir)), Some((cur_id, cur_host, cur_dir))) => {
                *last_id == cur_id && last_host == cur_host && last_dir.as_deref() == cur_dir
            }
            _ => false,
        };
        if unchanged {
            return false;
        }
        self.sync_active_session_repo(cx);
        true
    }

    /// Spawns background git/SSH repo probes for any open Session whose working directory
    /// is not yet present in `[repos]`, `dir_repo_cache`, or `in_flight_dir_lookups`.
    pub(super) fn sync_unprobed_session_repos(&mut self, cx: &mut Context<Self>) -> bool {
        if self.sim_mode {
            return false;
        }
        let targets = collect_unprobed_session_dirs(
            self.runtime.controller(),
            &self.tickets.config.repo_paths,
            &self.tickets.dir_repo_cache,
            &self.tickets.in_flight_dir_lookups,
        );
        if targets.is_empty() {
            return false;
        }
        for (host_id, normalized_dir) in targets {
            self.spawn_background_repo_lookup(host_id, normalized_dir, cx);
        }
        let active_key = self.active_session_lookup_key();
        self.tickets.update_loading_flag(active_key.as_ref());
        true
    }

    /// Forces an immediate backend cwd refresh for the active Session before syncing its repository and auto-fetching tickets.
    pub(super) fn refresh_active_session_cwd_and_repo(
        &mut self,
        check_stale_current_repo: bool,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = self.runtime.refresh_active_session_working_directory() {
            self.set_last_error("cockpit.tickets", err.to_string());
        }
        self.check_sessions_cwd_dirty(self.elapsed_ms());
        self.sync_active_session_repo_inner(true, check_stale_current_repo, cx);
        self.reschedule_deadline_timer(cx);
    }

    /// Resolves the active Session's repository, launching background git/SSH discovery or ticket auto-fetch when needed.
    pub(super) fn sync_active_session_repo(&mut self, cx: &mut Context<Self>) {
        self.sync_active_session_repo_inner(true, false, cx);
    }

    /// Resolves `current_repo` from `[repos]` and `dir_repo_cache`, optionally triggering background discovery/auto-fetch when `allow_background_io` is `true`.
    pub(super) fn sync_active_session_repo_inner(
        &mut self,
        allow_background_io: bool,
        check_stale_current_repo: bool,
        cx: &mut Context<Self>,
    ) {
        let next_cwd = self.active_session_cwd_snapshot();
        let cwd_changed = self.last_active_session_cwd != next_cwd;
        self.last_active_session_cwd = next_cwd;
        if self.sim_mode {
            return;
        }
        self.sync_status_bar_usage_poll_task(cx);
        let local_host_id = self.runtime.local_host_id().clone();
        let fallback_process_cwd = std::env::current_dir()
            .ok()
            .and_then(|cwd| cwd.to_str().map(ToString::to_string));

        let resolution = resolve_active_session_repo(
            self.runtime.controller(),
            &self.tickets.config.repo_paths,
            &self.tickets.dir_repo_cache,
            &local_host_id,
            fallback_process_cwd.as_deref(),
        );

        let previous_current_repo = self.tickets.current_repo.clone();
        let previous_syncing = self.tickets.sync_phase.is_syncing();
        match resolution {
            ActiveRepoResolution::Resolved(Some(repo)) => {
                let repo_changed = previous_current_repo.as_ref() != Some(&repo);
                self.tickets.discovered_repos.insert(repo.clone());
                self.tickets.current_repo = Some(repo.clone());
                self.tickets.rebuild_grouped(self.runtime.controller());
                let in_flight = self.tickets.in_flight_repo_fetches.contains(&repo)
                    || (self.tickets.refresh_in_flight
                        && self.tickets.refreshing_repos.contains(&repo));
                let unfetched = !self.tickets.fetched_repos.contains(&repo);
                let stale_current_repo = self.tickets.filter == TicketFilter::CurrentRepo
                    && self.window_is_active
                    && self.is_tickets_visible()
                    && self.tickets.status_error.is_none()
                    && (repo_changed || check_stale_current_repo)
                    && is_ticket_sync_stale(
                        self.tickets.repo_last_synced_ms.get(&repo).copied(),
                        self.elapsed_ms(),
                        TICKET_SYNC_STALE_THRESHOLD_MS,
                    );
                if allow_background_io && !in_flight && (unfetched || stale_current_repo) {
                    self.fetch_tickets_for_repo(repo, cx);
                }
            }
            ActiveRepoResolution::Resolved(None) => {
                self.tickets.current_repo = None;
                self.tickets.rebuild_grouped(self.runtime.controller());
            }
            ActiveRepoResolution::NeedsBackgroundLookup {
                host_id,
                normalized_dir,
            } => {
                self.tickets.current_repo = None;
                self.tickets.rebuild_grouped(self.runtime.controller());
                if allow_background_io {
                    self.spawn_background_repo_lookup(host_id, normalized_dir, cx);
                }
            }
        }
        let active_key = self.active_session_lookup_key();
        self.tickets.update_loading_flag(active_key.as_ref());
        if allow_background_io {
            self.maybe_refresh_active_daily_audit(false, cx);
        }
        let audit_pill_visible = self.is_status_bar_audit_pill_visible();
        if !audit_pill_visible {
            self.status_bar_breathing_next_ms = None;
        }
        let audit_breathing_changed = self.window_is_active
            && (self.status_bar_breathing_next_ms.is_some() != audit_pill_visible);
        if cwd_changed
            || self.tickets.current_repo != previous_current_repo
            || self.tickets.sync_phase.is_syncing() != previous_syncing
            || audit_breathing_changed
        {
            self.notify_panels(PanelDirtyMask::STATUS_BAR, cx);
            self.reschedule_deadline_timer(cx);
        }
    }

    /// Spawns a deduplicated background git/SSH probe for `(host_id, normalized_dir)`, caching `Ok(Some/None)` without caching transport errors.
    pub(super) fn spawn_background_repo_lookup(
        &mut self,
        host_id: HostId,
        normalized_dir: String,
        cx: &mut Context<Self>,
    ) {
        // Validate host existence BEFORE recording in-flight state (PROG-064, RULE-025).
        let Some(host_kind) = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .find(|host| host.id == host_id)
            .map(|host| host.kind.clone())
        else {
            return;
        };
        let cache_key = (host_id.clone(), normalized_dir.clone());
        if !self.tickets.in_flight_dir_lookups.insert(cache_key.clone()) {
            return;
        }
        let target = RepoDiscoveryTarget {
            host_id: host_id.clone(),
            host_kind,
            remote_config: self.remote_host_configs.get(&host_id).cloned(),
            normalized_dir,
        };
        let repo_paths = self.tickets.config.repo_paths.clone();
        let fallback_remote_hosts = self.configured_remote_ssh_hosts();

        cx.spawn(async move |this, cx| {
            let lookup_result = spawn_on_qos_queue(ThreadQosClass::Utility, move || {
                probe_repo_for_target(&target, &repo_paths, &fallback_remote_hosts)
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                shell.tickets.in_flight_dir_lookups.remove(&cache_key);
                let still_active = shell.active_session_lookup_key().as_ref() == Some(&cache_key);
                match lookup_result {
                    Ok(Some((slug, maybe_local_root))) => {
                        if let Some(root) = maybe_local_root {
                            shell
                                .tickets
                                .local_discovered_repo_paths
                                .entry(slug.clone())
                                .or_insert(root);
                        }
                        shell.tickets.discovered_repos.insert(slug.clone());
                        shell
                            .tickets
                            .dir_repo_cache
                            .insert(cache_key, Some(slug.clone()));
                        if still_active {
                            shell.sync_active_session_repo(cx);
                        } else {
                            shell.tickets.rebuild_grouped(shell.runtime.controller());
                            let in_flight = shell.tickets.in_flight_repo_fetches.contains(&slug)
                                || (shell.tickets.refresh_in_flight
                                    && shell.tickets.refreshing_repos.contains(&slug));
                            if !in_flight && !shell.tickets.fetched_repos.contains(&slug) {
                                shell.fetch_tickets_for_repo(slug, cx);
                            }
                            shell.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
                        }
                    }
                    Ok(None) => {
                        shell.tickets.dir_repo_cache.insert(cache_key, None);
                        if still_active {
                            shell.sync_active_session_repo(cx);
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "owo-mux background repo lookup ({}:{}) failed: {err}",
                            cache_key.0, cache_key.1
                        );
                    }
                }
                let active_key = shell.active_session_lookup_key();
                shell.tickets.update_loading_flag(active_key.as_ref());
                shell.reschedule_deadline_timer(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Fetches open Tickets for a single `repo` in the background, guarded by per-repo fetch generations against stale overwrites.
    pub(super) fn fetch_tickets_for_repo(&mut self, repo: RepoSlug, cx: &mut Context<Self>) {
        if !self.tickets.in_flight_repo_fetches.insert(repo.clone()) {
            return;
        }
        let generation = self.tickets.bump_repo_fetch_generation(&repo);
        let active_key = self.active_session_lookup_key();
        self.tickets.update_loading_flag(active_key.as_ref());
        self.reschedule_deadline_timer_if_sooner(cx);
        let _ = self.push_built_in_webview_snapshot_if_active(false);
        let source = self.tickets.source.clone();

        cx.spawn(async move |this, cx| {
            let fetch_repo = repo.clone();
            let result = spawn_future_on_qos_queue(ThreadQosClass::Utility, async move {
                source.list_open(&fetch_repo).await
            })
            .await;

            let _ = this.update(cx, |shell, cx| {
                shell.tickets.in_flight_repo_fetches.remove(&repo);
                let is_current_generation =
                    shell.tickets.repo_fetch_generations.get(&repo).copied() == Some(generation);
                let is_active_repo = shell.tickets.current_repo.as_ref() == Some(&repo);
                match result {
                    Ok(open_tickets) => {
                        if is_current_generation {
                            let now_ms = shell.elapsed_ms();
                            shell.notify_completed_tickets_for_repo(&repo, &open_tickets, now_ms);
                            shell.tickets.record_repo_synced(&repo, now_ms);
                            shell.tickets.discovered_repos.insert(repo.clone());
                            merge_repo_ticket_records(
                                &mut shell.tickets.records,
                                &repo,
                                open_tickets,
                            );
                            if is_active_repo && !shell.tickets.refresh_in_flight {
                                shell.tickets.status_error = None;
                            }
                            shell.sync_tickets_to_controller();
                        }
                    }
                    Err(err) => {
                        if is_current_generation
                            && is_active_repo
                            && !shell.tickets.refresh_in_flight
                        {
                            shell.tickets.status_error = Some(err.to_string());
                        }
                    }
                }
                let active_key = shell.active_session_lookup_key();
                shell.tickets.update_loading_flag(active_key.as_ref());
                shell.reschedule_deadline_timer(cx);
                let _ = shell.push_built_in_webview_snapshot_if_active(false);
                cx.notify();
            });
        })
        .detach();
    }

    /// Projects all fetched `TicketRecord`s into `CockpitRuntime` domain tickets and rebuilds the panel's cached sections.
    pub(super) fn sync_tickets_to_controller(&mut self) {
        if let Some(selected_id) = self.selected_kanban_ticket_id.as_ref()
            && !self
                .tickets
                .records
                .iter()
                .any(|record| &record.id == selected_id)
        {
            self.selected_kanban_ticket_id = None;
        }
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
        let _ = self.push_built_in_webview_snapshot_if_active(false);
    }

    /// Hit-tests `position` in `role`, builds a `TerminalMouseEvent`, and sends it to `role`'s bound PTY.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch_pane_mouse_event(
        &mut self,
        role: TerminalPaneRole,
        action: TerminalMouseAction,
        button: Option<TerminalMouseButton>,
        modifiers: gpui::Modifiers,
        position: Point<Pixels>,
        any_button_pressed: bool,
        notify_on_send: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((surface, surface_x_px, surface_y_px, cell)) = ({
            let pane = self.pane_entity(role).read(cx);
            pane.cached_snapshot.as_deref().and_then(|snapshot| {
                pane.selection
                    .mouse_surface_and_position(position, snapshot)
            })
        }) else {
            return false;
        };
        let mouse_event = TerminalMouseEvent {
            action,
            button,
            modifiers: to_key_modifiers(modifiers),
            surface_x_px,
            surface_y_px,
            cell,
            any_button_pressed,
        };
        if action == TerminalMouseAction::Motion {
            return self.forward_coalesced_mouse_report(role, mouse_event, surface, 1, cx);
        }
        // Held-back drag motion and wheel notches go out first so the app sees them before the button.
        self.flush_mouse_reports(role, false, cx);
        let Some(session_id) = self.pane_session_id(role) else {
            return false;
        };
        let sent = self.send_mouse_report_bytes(session_id, &mouse_event, surface, 1, cx);
        if sent && notify_on_send {
            cx.notify();
        }
        sent
    }

    /// Hands a motion or wheel report (by `event.action`) to `role`'s `mouse_reports`, sending it now when its lane had a quiet
    /// frame and otherwise arming the frame-boundary flush. Returns `true` when bytes were written now.
    pub(crate) fn forward_coalesced_mouse_report(
        &mut self,
        role: TerminalPaneRole,
        event: TerminalMouseEvent,
        surface: TerminalMouseSurface,
        steps: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(session_id) = self.pane_session_id(role) else {
            return false;
        };
        let report = MouseReport {
            session_id,
            event,
            surface,
            steps,
        };
        let now_ms = self.elapsed_ms();
        let ready = self.pane_entity(role).update(cx, |pane, _| {
            if event.action == TerminalMouseAction::Motion {
                pane.mouse_reports.offer_motion(report, now_ms)
            } else {
                pane.mouse_reports.offer_wheel(report, now_ms)
            }
        });
        let sent = ready.is_some_and(|report| self.send_mouse_report(role, report, cx));
        self.arm_mouse_flush(role, cx);
        sent
    }

    /// Sends the reports `role`'s `mouse_reports` holds (only those whose frame has passed when `due_only`).
    pub(super) fn flush_mouse_reports(
        &mut self,
        role: TerminalPaneRole,
        due_only: bool,
        cx: &mut Context<Self>,
    ) {
        let now_ms = self.elapsed_ms();
        let reports = self.pane_entity(role).update(cx, |pane, _| {
            if due_only {
                pane.mouse_reports.take_due(now_ms)
            } else {
                pane.mouse_reports.take_all()
            }
        });
        let [motion, wheel] = reports;
        if let Some(report) = motion {
            self.send_mouse_report(role, report, cx);
        }
        if let Some(report) = wheel {
            self.send_mouse_report(role, report, cx);
        }
        self.arm_mouse_flush(role, cx);
    }

    /// Writes `report` and starts its lane's frame. Drops it when its pane is no longer bound to `report.session_id`
    /// or the app stopped capturing the mouse.
    pub(super) fn send_mouse_report(
        &mut self,
        role: TerminalPaneRole,
        report: MouseReport,
        cx: &mut Context<Self>,
    ) -> bool {
        let sent = self.pane_session_id(role) == Some(report.session_id)
            && self.query_pane_mouse_tracking(role, cx)
            && self.send_mouse_report_bytes(
                report.session_id,
                &report.event,
                report.surface,
                report.steps,
                cx,
            );
        if sent {
            let now_ms = self.elapsed_ms();
            self.pane_entity(role)
                .update(cx, |pane, _| pane.mouse_reports.mark_sent(&report, now_ms));
        }
        sent
    }

    /// Encodes `event` `steps` times into one write to `session_id`'s PTY, recording any backend error.
    pub(super) fn send_mouse_report_bytes(
        &mut self,
        session_id: SessionId,
        event: &TerminalMouseEvent,
        surface: TerminalMouseSurface,
        steps: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        match self
            .runtime
            .send_mouse_wheel_to_session(session_id, event, surface, steps)
        {
            Ok(true) => {
                self.last_error = None;
                true
            }
            Ok(false) => false,
            Err(err) => {
                self.set_last_error("cockpit.tickets", err.to_string());
                cx.notify();
                false
            }
        }
    }

    /// Refreshes the active snapshot and dispatches safe immediate or 2-phase click-to-position cursor arrows for `cell`.
    pub(super) fn dispatch_click_to_cursor(
        &mut self,
        cell: owo_mux_core::TerminalCellPoint,
        trigger: ClickCursorTrigger,
        cx: &mut Context<Self>,
    ) {
        if !self.ensure_fresh_pane_snapshot(TerminalPaneRole::Center, cx) {
            cx.notify();
            return;
        }
        let snapshot = self.center_terminal_pane.read(cx).cached_snapshot.clone();
        if let Some(snapshot) = snapshot.as_deref() {
            self.runtime.set_timestamp_ms(self.elapsed_ms());
            match self
                .runtime
                .click_to_position_active_cursor(cell, snapshot, trigger)
            {
                Ok(true) => {
                    self.last_error = None;
                    self.mark_pane_snapshot_dirty(TerminalPaneRole::Center, cx);
                    cx.notify();
                }
                Ok(false) => {}
                Err(err) => {
                    self.set_last_error("cockpit.tickets", err.to_string());
                    cx.notify();
                }
            }
        }
    }

    /// GPUI action handler toggling the 4-column Tickets Kanban board pop-up modal (`Cmd+M` / `Cmd+Shift+K` / menu).
    pub(super) fn handle_toggle_tickets_kanban(
        &mut self,
        _: &ToggleTicketsKanban,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_tickets_kanban(window, cx);
    }

    /// Toggles the built-in `owo-mux://kanban` WebView Session open/focused or closed.
    pub(crate) fn toggle_tickets_kanban(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if is_built_in_surface_active(self.runtime.controller(), MuxBuiltInSurface::Kanban) {
            self.close_tickets_kanban(window, cx);
        } else {
            self.open_tickets_kanban(window, cx);
        }
    }

    /// Shared state transition opening/focusing the built-in `owo-mux://kanban` WebView Session (`RULE-027`).
    pub(super) fn open_tickets_kanban_inner(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        self.command_palette = None;
        self.dismiss_transient_overlays(cx);
        self.end_all_pane_interactions(cx);
        if self.right_drawer_resize.end_drag() {
            self.artifact_panel.invalidate_bounds();
        }
        self.open_built_in_webview_session(MuxBuiltInSurface::Kanban, window, cx)?;
        self.sync_modal_webview_occlusion();
        self.maybe_auto_refresh_stale_tickets(cx);
        let _ = self.push_built_in_webview_snapshot_if_active(true);
        self.reschedule_deadline_timer(cx);
        Ok(())
    }

    /// Opens or focuses the built-in `owo-mux://kanban` WebView Session.
    pub(crate) fn open_tickets_kanban(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = self.open_tickets_kanban_inner(Some(window), cx) {
            self.set_last_error("cockpit.tickets", err.to_string());
        }
        cx.notify();
    }

    /// Shared state transition closing any open `owo-mux://kanban` built-in WebView Session (`RULE-027`).
    pub(super) fn close_tickets_kanban_inner(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        self.tickets.cancel_dispatch();
        self.tickets.dismiss_runbook_popover();
        self.selected_kanban_ticket_id = None;
        for id in built_in_surface_session_ids(self.runtime.controller(), MuxBuiltInSurface::Kanban)
        {
            self.close_session_inner(id, None, false, cx)?;
        }
        self.sync_modal_webview_occlusion();
        self.reschedule_deadline_timer(cx);
        Ok(())
    }

    /// Closes any open `owo-mux://kanban` built-in WebView Session and restores terminal focus.
    pub(crate) fn close_tickets_kanban(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = self.close_tickets_kanban_inner(cx) {
            self.set_last_error("cockpit.tickets", err.to_string());
        }
        self.focus_center_terminal(window, cx);
        cx.notify();
    }

    /// Shared state transition opening/focusing `owo-mux://kanban` with `record` selected in the Ticket Detail drawer (`RULE-027`).
    pub(super) fn open_ticket_detail_inner(
        &mut self,
        record: TicketRecord,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        self.selected_kanban_ticket_id = Some(record.id);
        self.open_tickets_kanban_inner(window, cx)
    }

    /// Opens/focuses the built-in `owo-mux://kanban` WebView Session with `record` selected in Ticket Detail.
    pub(crate) fn open_ticket_detail(
        &mut self,
        record: TicketRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = self.open_ticket_detail_inner(record, Some(window), cx) {
            self.set_last_error("cockpit.tickets", err.to_string());
        }
        cx.notify();
    }

    /// Clears the selected Ticket Detail inside `owo-mux://kanban` without closing the Kanban Session.
    pub(crate) fn close_ticket_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_kanban_ticket_id.take().is_none() {
            return;
        }
        self.tickets.dismiss_runbook_popover();
        let _ = self.push_built_in_webview_snapshot_if_active(true);
        self.focus_center_terminal(window, cx);
        cx.notify();
    }

    /// Dismisses any open runbook step-progress popover.
    pub(crate) fn dismiss_runbook_popover(&mut self, cx: &mut Context<Self>) {
        if self.tickets.dismiss_runbook_popover() {
            cx.notify();
        }
    }

    /// Opens a validated `http://` or `https://` GitHub Ticket URL in the default macOS browser (`PROG-064`).
    pub(crate) fn open_safe_ticket_url(&self, url: &str, cx: &mut Context<Self>) {
        if is_safe_openable_url(url) {
            cx.open_url(url);
        }
    }

    /// Toggles the collapsible Global Context Tickets section for `session_id` with 0 Hz idle preserved (`#513`, `#718`).
    pub(crate) fn toggle_ticket_session_section(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        let default_expanded = self.runtime.controller().active_session_id() == Some(session_id)
            || self.tickets.cached_session_groups.len() == 1;
        self.tickets
            .section_collapse
            .toggle(session_id, default_expanded);
        self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
    }
}
