use super::*;

/// Picks trimmed `working_directory` for `Cmd+C` copy on Session Tracker / `Cmd+K` history items, falling back to `title` (`RULE-027`).
pub(super) fn copy_text_for_history_target(working_directory: Option<&str>, title: &str) -> String {
    working_directory
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
        .unwrap_or(title)
        .to_string()
}

/// Records a closed remote `tmux` pane: marks its Host as managed and, for adopted (still-live
/// detached) panes, persists the pane ID in `dismissed_remote_panes` and retains it in
/// `unadopted_remote_panes` for on-demand re-attach.
pub(super) fn record_closed_remote_pane(
    local_host_id: &HostId,
    closed_pane_info: Option<(DiscoveredRemotePane, bool)>,
    dismissed_remote_panes: &mut BTreeMap<HostId, BTreeSet<String>>,
    saved_remote_roster_hosts: &mut HashSet<HostId>,
    unadopted_remote_panes: &mut Vec<DiscoveredRemotePane>,
) {
    let Some((pane_info, adopted)) = closed_pane_info else {
        return;
    };
    if &pane_info.host_id == local_host_id {
        return;
    }
    saved_remote_roster_hosts.insert(pane_info.host_id.clone());
    if adopted {
        record_dismissed_remote_pane(
            dismissed_remote_panes,
            pane_info.host_id.clone(),
            pane_info.pane.pane_id.clone(),
        );
        if !pane_info.pane.is_dead {
            upsert_discovered_pane(unadopted_remote_panes, pane_info);
        }
    }
}

/// Synchronizes `unadopted_remote_panes` for synced remote Hosts against live unattached panes reported by backends.
pub(super) fn sync_unadopted_remote_panes_from_backend(
    unadopted: &mut Vec<DiscoveredRemotePane>,
    synced_remote_hosts: &HashSet<HostId>,
    attached_panes: &HashSet<(HostId, String)>,
    pending_remote_sessions: &[(usize, PersistedSession)],
    backend_unattached: Vec<DiscoveredRemotePane>,
) {
    unadopted.retain(|pane| {
        !synced_remote_hosts.contains(&pane.host_id)
            && !attached_panes.contains(&(pane.host_id.clone(), pane.pane.pane_id.clone()))
    });
    for pane in backend_unattached {
        if !synced_remote_hosts.contains(&pane.host_id) {
            continue;
        }
        if attached_panes.contains(&(pane.host_id.clone(), pane.pane.pane_id.clone())) {
            continue;
        }
        let is_pending = pending_remote_sessions.iter().any(|(_, entry)| {
            entry.host_id == pane.host_id
                && entry.tmux_pane_id.as_deref() == Some(pane.pane.pane_id.as_str())
        });
        if is_pending {
            continue;
        }
        upsert_discovered_pane(unadopted, pane);
    }
}

/// Outcome returned by `reconcile_discovered_panes_into_runtime`.
#[derive(Default)]
pub(super) struct ReconcileDiscoveredOutcome {
    /// `true` when at least one discovered `tmux` pane was adopted into the runtime.
    pub(super) adopted_any: bool,
    /// `true` when at least one stale pending entry was pruned after a Host completed initial sync.
    pub(super) pruned_any: bool,
    /// `true` when an adopted Session restored a linked Ticket requiring Tickets Panel refresh.
    pub(super) adopted_linked_ticket: bool,
    /// `true` when a deferred fallback local shell was spawned after all `tmux` Hosts settled empty.
    pub(super) spawned_fallback_shell: bool,
    /// First non-fatal backend/runtime error observed during reconciliation, if any.
    pub(super) first_error: Option<CoreError>,
    /// Restored `(session_id, custom_buddy_id)` pairs from adopted persisted `tmux` Sessions.
    pub(super) restored_custom_buddies: Vec<(SessionId, String)>,
}

/// Drains discovered `tmux` panes, adopts eligible saved/local/first-seen panes in saved order,
/// keeps dismissed or unrelated remote panes in `unadopted_remote_panes`, prunes synced pending
/// entries, and spawns a fallback local shell once all configured `tmux` Hosts settle with zero sessions.
#[allow(clippy::too_many_arguments)]
pub(super) fn reconcile_discovered_panes_into_runtime(
    runtime: &mut AppRuntime,
    buddies: &mut owo_mux_core::BuddyStateController,
    pending_remote_sessions: &mut Vec<(usize, PersistedSession)>,
    live_saved_session_slots: &mut HashMap<SessionId, usize>,
    user_reordered_sessions: bool,
    user_switched_session: bool,
    pruned_remote_hosts: &mut HashSet<HostId>,
    saved_remote_roster_hosts: &mut HashSet<HostId>,
    dismissed_remote_panes: &mut BTreeMap<HostId, BTreeSet<String>>,
    unadopted_remote_panes: &mut Vec<DiscoveredRemotePane>,
    startup_fallback_shell_pending: &mut bool,
    next_session_label_number: &mut u64,
) -> ReconcileDiscoveredOutcome {
    let mut outcome = ReconcileDiscoveredOutcome::default();
    let local_host_id = runtime.local_host_id().clone();
    let synced_tmux_hosts = runtime.session_backend().synced_tmux_host_ids();
    let mut discovered = runtime.session_backend_mut().drain_discovered_panes();
    sort_discovered_panes_by_persisted_order(&mut discovered, pending_remote_sessions);

    for pane in discovered {
        let matched_persisted = take_matching_indexed_persisted_remote(
            pending_remote_sessions,
            &pane.host_id,
            &pane.pane.pane_id,
        )
        .or_else(|| {
            if pane.host_id == local_host_id {
                take_first_legacy_local_persisted(pending_remote_sessions, &local_host_id)
            } else {
                None
            }
        });

        if pane.host_id != local_host_id
            && !should_auto_adopt_discovered_remote_pane(
                &pane.host_id,
                &pane.pane.pane_id,
                matched_persisted.is_some(),
                saved_remote_roster_hosts,
                dismissed_remote_panes,
            )
        {
            if !pane.pane.is_dead {
                upsert_discovered_pane(unadopted_remote_panes, pane);
            }
            continue;
        }

        let (title, should_pin) = resolve_adopted_pane_title_and_pin(
            &pane,
            &local_host_id,
            matched_persisted.as_ref().map(|(_, entry)| entry),
        );
        match runtime.adopt_session(&pane.host_id, title, pane.pane.working_directory.clone()) {
            Ok(session_id) => {
                let viewport = runtime.viewport_size();
                if let Err(err) = runtime
                    .session_backend_mut()
                    .adopt_pane(session_id, &pane, viewport)
                {
                    if let Some(saved) = matched_persisted {
                        pending_remote_sessions.push(saved);
                    }
                    if let Err(close_err) = runtime.close_session(session_id) {
                        eprintln!(
                            "owo-mux failed to roll back adopted session {session_id}: {close_err}"
                        );
                    }
                    if outcome.first_error.is_none() {
                        outcome.first_error = Some(err);
                    }
                } else {
                    unadopted_remote_panes.retain(|entry| {
                        !(entry.host_id == pane.host_id && entry.pane.pane_id == pane.pane.pane_id)
                    });
                    if pane.host_id != local_host_id {
                        clear_dismissed_remote_pane(
                            dismissed_remote_panes,
                            &pane.host_id,
                            &pane.pane.pane_id,
                        );
                    }
                    if should_pin
                        && let Err(pin_err) = runtime.set_session_user_named(session_id, true)
                    {
                        eprintln!("owo-mux failed to pin adopted session: {pin_err}");
                    }
                    if let Some((saved_slot, saved)) = matched_persisted {
                        if !user_reordered_sessions {
                            if let Some(target_index) = persisted_adoption_target_index(
                                runtime.controller().sessions(),
                                session_id,
                                saved_slot,
                                live_saved_session_slots,
                            ) && let Err(reorder_err) =
                                runtime.reorder_session(session_id, target_index)
                            {
                                eprintln!(
                                    "owo-mux failed to restore saved order for adopted session {session_id}: {reorder_err}"
                                );
                            }
                            live_saved_session_slots.insert(session_id, saved_slot);
                        }
                        if saved.linked_ticket_id.is_some() {
                            outcome.adopted_linked_ticket = true;
                        }
                        if let Err(meta_err) =
                            apply_restored_session_metadata(runtime, buddies, session_id, &saved)
                        {
                            eprintln!(
                                "owo-mux failed to restore metadata for remote session {session_id}: {meta_err}"
                            );
                        }
                        if let Some(custom_id) = saved.custom_buddy_id.clone() {
                            outcome
                                .restored_custom_buddies
                                .push((session_id, custom_id));
                        }
                        if saved.active
                            && !user_switched_session
                            && let Err(focus_err) = runtime.focus_session(session_id)
                        {
                            eprintln!(
                                "owo-mux failed to focus restored remote session {session_id}: {focus_err}"
                            );
                        }
                    }
                    outcome.adopted_any = true;
                }
            }
            Err(err) => {
                if let Some(saved) = matched_persisted {
                    pending_remote_sessions.push(saved);
                }
                if outcome.first_error.is_none() {
                    outcome.first_error = Some(err);
                }
            }
        }
    }

    let mut newly_synced_remote_host = false;
    for host_id in synced_tmux_hosts {
        if pruned_remote_hosts.insert(host_id.clone()) {
            if host_id != local_host_id {
                saved_remote_roster_hosts.insert(host_id.clone());
                newly_synced_remote_host = true;
            }
            let before_len = pending_remote_sessions.len();
            pending_remote_sessions.retain(|(_, entry)| entry.host_id != host_id);
            if pending_remote_sessions.len() != before_len {
                outcome.pruned_any = true;
            }
        }
    }

    let backend_unattached_dirty = runtime.session_backend().take_remote_unattached_dirty();
    if outcome.adopted_any
        || outcome.pruned_any
        || newly_synced_remote_host
        || backend_unattached_dirty
    {
        let synced_remote_hosts: HashSet<HostId> = pruned_remote_hosts
            .iter()
            .filter(|host_id| *host_id != &local_host_id)
            .cloned()
            .collect();
        if !synced_remote_hosts.is_empty() {
            let attached_panes: HashSet<(HostId, String)> = runtime
                .controller()
                .sessions()
                .iter()
                .filter_map(|session| {
                    let pane_id = runtime.session_backend().session_tmux_pane_id(session.id)?;
                    Some((session.host_id.clone(), pane_id))
                })
                .collect();
            let backend_unattached = runtime.session_backend().remote_unattached_live_panes();
            sync_unadopted_remote_panes_from_backend(
                unadopted_remote_panes,
                &synced_remote_hosts,
                &attached_panes,
                pending_remote_sessions,
                backend_unattached,
            );
        }
    }

    if !runtime.controller().sessions().is_empty() {
        *startup_fallback_shell_pending = false;
    } else if *startup_fallback_shell_pending
        && runtime
            .session_backend()
            .are_all_tmux_hosts_settled(pruned_remote_hosts)
    {
        *startup_fallback_shell_pending = false;
        let initial_title = default_shell_label();
        match runtime.spawn_local_session(initial_title, None) {
            Ok(_) => {
                outcome.spawned_fallback_shell = true;
            }
            Err(err) => {
                if outcome.first_error.is_none() {
                    outcome.first_error = Some(err);
                }
            }
        }
    }

    if outcome.adopted_any || outcome.spawned_fallback_shell {
        bump_next_session_label_number(
            next_session_label_number,
            runtime.controller().sessions().len(),
        );
    }

    outcome
}

/// Attaches a live remote `tmux` pane from `unadopted_remote_panes` into `runtime`, clearing it from
/// `dismissed_remote_panes` and rolling back both collections cleanly if backend adoption fails (`PROG-064`).
pub(super) fn attach_unadopted_remote_pane_in_runtime(
    runtime: &mut AppRuntime,
    unadopted_remote_panes: &mut Vec<DiscoveredRemotePane>,
    dismissed_remote_panes: &mut BTreeMap<HostId, BTreeSet<String>>,
    host_id: &HostId,
    pane_id: &str,
) -> Result<SessionId, CoreError> {
    let position = unadopted_remote_panes
        .iter()
        .position(|entry| &entry.host_id == host_id && entry.pane.pane_id == pane_id)
        .ok_or_else(|| {
            CoreError::backend(
                "attach unadopted remote pane",
                format!("remote pane {pane_id} on host {host_id} is not available"),
            )
        })?;
    let pane = unadopted_remote_panes.remove(position);
    let (title, should_pin) =
        resolve_adopted_pane_title_and_pin(&pane, runtime.local_host_id(), None);
    let session_id =
        match runtime.adopt_session(&pane.host_id, title, pane.pane.working_directory.clone()) {
            Ok(id) => id,
            Err(err) => {
                unadopted_remote_panes.insert(position, pane);
                return Err(err);
            }
        };
    let viewport = runtime.viewport_size();
    if let Err(err) = runtime
        .session_backend_mut()
        .adopt_pane(session_id, &pane, viewport)
    {
        if let Err(close_err) = runtime.close_session(session_id) {
            eprintln!(
                "owo-mux failed to roll back attached remote session {session_id}: {close_err}"
            );
        }
        unadopted_remote_panes.insert(position, pane);
        return Err(err);
    }
    if should_pin && let Err(pin_err) = runtime.set_session_user_named(session_id, true) {
        eprintln!("owo-mux failed to pin attached remote session: {pin_err}");
    }
    clear_dismissed_remote_pane(dismissed_remote_panes, host_id, pane_id);
    Ok(session_id)
}

/// Resolves `(canonical_profile_id, DispatchSpawnCommand)` for spawning or restoring a configured `[agents.<id>]`
/// profile through the shared login-shell `PATH`-bootstrapped wrapper (`RULE-024`, `RULE-027`).
pub(super) fn resolve_agent_profile_spawn_command(
    agents: &AgentRegistry,
    profile_id: &str,
    dangerously_skip_permissions: bool,
    working_directory: Option<String>,
    host: &Host,
    login_shell: &str,
) -> Option<(String, DispatchSpawnCommand)> {
    let profile = agents.resolve_profile(profile_id)?;
    let args =
        agents.apply_skip_permissions_flag(&profile.id, Vec::new(), dangerously_skip_permissions);
    let args = if matches!(host.kind, HostKind::Local) {
        let args = apply_local_harness_status_line(
            agents,
            &profile.id,
            args,
            working_directory.as_deref(),
        );
        apply_local_session_id(agents, &profile.id, args)
    } else {
        args
    };
    let spawn = build_agent_spawn_command(
        &profile.command,
        &args,
        working_directory,
        host,
        login_shell,
    );
    Some((profile.id.clone(), spawn))
}

/// Initial slash-command prompt sent to OwO Helper (uses the native `owo-harness` plugin prefix).
pub(super) const HELPER_INITIAL_PROMPT: &str = "/owo-harness:owo";

/// Default fast model passed when OwO Helper launches Antigravity (`agy`) and `[dispatch].helper_model` is unset.
pub(super) const DEFAULT_AGY_HELPER_MODEL: &str = "gemini-4-neon-low";

/// Default reasoning effort passed when OwO Helper launches `agy` or `claude` and `[dispatch].helper_effort` is unset.
pub(super) const DEFAULT_HELPER_EFFORT: &str = "low";

/// Builds inline `--mcp-config` JSON wiring `owo mcp` for CLIs that accept inline MCP config flags (`claude`).
pub(super) fn build_helper_owo_mcp_config_json(owo_cli_binary: &Path) -> Option<String> {
    let command = owo_cli_binary.to_str().filter(|s| !s.is_empty())?;
    let mut owo_server = BTreeMap::new();
    owo_server.insert(
        "command".to_string(),
        JsonValue::String(command.to_string()),
    );
    owo_server.insert(
        "args".to_string(),
        JsonValue::Array(vec![JsonValue::String("mcp".to_string())]),
    );
    let mut servers = BTreeMap::new();
    servers.insert("owo".to_string(), JsonValue::Object(owo_server));
    let mut root = BTreeMap::new();
    root.insert("mcpServers".to_string(), JsonValue::Object(servers));
    Some(JsonValue::Object(root).to_json_string())
}

/// Resolves the OwO Helper agent profile and optional `--model` override.
/// Explicit `[dispatch].helper_agent` / `[dispatch].helper_model` from `mux.toml` always take
/// precedence over shared `owo.toml` `[defaults]` so helper-specific agent/model pairs stay aligned.
pub(super) fn resolve_helper_agent_and_model<'a>(
    tickets_config: &'a TicketsConfig,
    shared_defaults: &'a OwoSharedDefaultsConfig,
    fallback_agent: &str,
) -> (String, Option<&'a str>) {
    let helper_agent = tickets_config
        .helper_agent
        .clone()
        .or_else(|| shared_defaults.default_coding_agent.clone())
        .unwrap_or_else(|| fallback_agent.to_string());
    let helper_model = resolve_helper_model(tickets_config, shared_defaults);
    (helper_agent, helper_model)
}

/// Resolves the optional `--model` override for OwO Helper, preferring `[dispatch].helper_model`
/// over `owo.toml` `[defaults].default_model`, and skipping `default_model` when
/// `[dispatch].helper_agent` explicitly selects a different agent than `default_coding_agent`.
pub(super) fn resolve_helper_model<'a>(
    tickets_config: &'a TicketsConfig,
    shared_defaults: &'a OwoSharedDefaultsConfig,
) -> Option<&'a str> {
    if let Some(model) = tickets_config.helper_model.as_deref() {
        return Some(model);
    }
    let helper_overrides_agent = tickets_config
        .helper_agent
        .as_deref()
        .is_some_and(|agent| {
            shared_defaults
                .default_coding_agent
                .as_deref()
                .is_none_or(|default_agent| !agent.eq_ignore_ascii_case(default_agent))
        });
    if helper_overrides_agent {
        None
    } else {
        shared_defaults.default_model.as_deref()
    }
}

/// Resolves the local spawn command for the dedicated OwO Helper session, launching the configured
/// `[dispatch].helper_agent` (or default coding agent profile) with `/owo-harness:owo` pre-loaded,
/// `--model` / `--effort` (defaulting to fast Neon on `agy` and `low` effort on `agy` and `claude`),
/// and pre-wired `owo mcp` via `--mcp-config <json>` (separated from positional prompt args by `--`)
/// where supported, or falling back to an interactive local login shell when only `zsh` is available.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_helper_session_spawn_command(
    agents: &AgentRegistry,
    profile_id: &str,
    helper_model: Option<&str>,
    helper_effort: Option<&str>,
    owo_cli_binary: Option<&Path>,
    dangerously_skip_permissions: bool,
    host: &Host,
    login_shell: &str,
) -> (Option<String>, DispatchSpawnCommand) {
    let Some(profile) = agents.resolve_profile(profile_id) else {
        return (
            None,
            DispatchSpawnCommand {
                program: None,
                args: Vec::new(),
                working_directory: None,
            },
        );
    };
    if profile.id.eq_ignore_ascii_case("zsh") {
        return (
            Some(profile.id.clone()),
            DispatchSpawnCommand {
                program: None,
                args: Vec::new(),
                working_directory: None,
            },
        );
    }
    let resolved_model = helper_model.or_else(|| {
        profile
            .id
            .eq_ignore_ascii_case("agy")
            .then_some(DEFAULT_AGY_HELPER_MODEL)
    });
    let resolved_effort = helper_effort.or_else(|| {
        (profile.id.eq_ignore_ascii_case("agy") || profile.id.eq_ignore_ascii_case("claude"))
            .then_some(DEFAULT_HELPER_EFFORT)
    });
    let mut prompt_args: Vec<String> = Vec::new();
    if let Some(model) = resolved_model {
        prompt_args.push("--model".to_string());
        prompt_args.push(model.to_string());
    }
    if let Some(effort) = resolved_effort
        && (profile.id.eq_ignore_ascii_case("agy") || profile.id.eq_ignore_ascii_case("claude"))
    {
        prompt_args.push("--effort".to_string());
        prompt_args.push(effort.to_string());
    }
    if profile.id.eq_ignore_ascii_case("claude")
        && let Some(owo_bin) = owo_cli_binary
        && let Some(mcp_json) = build_helper_owo_mcp_config_json(owo_bin)
    {
        prompt_args.push("--mcp-config".to_string());
        prompt_args.push(mcp_json);
        if profile.prompt_args.first().is_some_and(|arg| {
            !arg.replace("{prompt}", HELPER_INITIAL_PROMPT)
                .starts_with('-')
        }) {
            prompt_args.push("--".to_string());
        }
    }
    prompt_args.extend(
        profile
            .prompt_args
            .iter()
            .map(|arg| arg.replace("{prompt}", HELPER_INITIAL_PROMPT)),
    );
    let args =
        agents.apply_skip_permissions_flag(&profile.id, prompt_args, dangerously_skip_permissions);
    let args = if matches!(host.kind, HostKind::Local) {
        let args = apply_local_harness_status_line(agents, &profile.id, args, None);
        apply_local_session_id(agents, &profile.id, args)
    } else {
        args
    };
    let spawn = build_agent_spawn_command(&profile.command, &args, None, host, login_shell);
    (Some(profile.id.clone()), spawn)
}

/// Finalizes a freshly spawned docked OwO Helper session: closes any prior `is_helper` sessions
/// (never demoting them into the sidebar), marks the new session as Helper with locked title/profile,
/// and restores `previous_active` (clearing Center Stage active focus if `previous_active` was `None`).
pub(super) fn finalize_docked_helper_spawn(
    runtime: &mut AppRuntime,
    session_id: SessionId,
    profile_id: Option<String>,
    previous_active: Option<SessionId>,
) {
    let stale_helper_ids: Vec<SessionId> = runtime
        .controller()
        .sessions()
        .iter()
        .filter(|s| {
            s.is_helper
                && !runtime.controller().is_coupled_driver_session(s.id)
                && s.id != session_id
        })
        .map(|s| s.id)
        .collect();
    for stale_id in stale_helper_ids {
        if let Err(err) = runtime.close_session(stale_id) {
            eprintln!("owo-mux failed to close stale OwO Helper session {stale_id}: {err}");
        }
    }
    if let Err(err) = runtime.set_session_helper(session_id, true) {
        eprintln!("owo-mux failed to mark OwO Helper session: {err}");
    }
    if let Err(err) = runtime.rename_session(session_id, "OwO Helper".to_string()) {
        eprintln!("owo-mux failed to lock OwO Helper session title: {err}");
    }
    if let Some(canonical_profile_id) = profile_id
        && let Err(err) = runtime.set_session_agent_profile(session_id, Some(canonical_profile_id))
    {
        eprintln!("owo-mux failed to record agent profile for OwO Helper session: {err}");
    }
    if let Some(prev_id) = previous_active
        && prev_id != session_id
        && runtime.controller().session(prev_id).is_some()
    {
        if let Err(err) = runtime.focus_session(prev_id) {
            eprintln!("owo-mux failed to preserve center-stage session after Helper spawn: {err}");
        }
    } else if runtime.controller().active_session_id() == Some(session_id) {
        runtime.clear_active_session();
    }
}

/// Extracts a trailing `#N` label suffix (for example `"zsh #4"` -> `Some(4)`) to prevent duplicate numbers after restore.
pub(super) fn parse_trailing_session_number(title: &str) -> Option<u64> {
    let (_, suffix) = title.rsplit_once('#')?;
    let trimmed = suffix.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<u64>().ok()
}

/// Computes a deterministic hash fingerprint over every live Session's `(id, title, working_directory)` and whether
/// its tmux pane id is known, so a pane that binds after an async spawn re-saves `sessions.json`.
pub(super) fn compute_sessions_cwd_hash(
    controller: &CockpitController,
    has_pane_id: impl Fn(SessionId) -> bool,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    for session in controller.sessions() {
        session.id.raw().hash(&mut hasher);
        has_pane_id(session.id).hash(&mut hasher);
        session.title.as_str().hash(&mut hasher);
        session.working_directory.as_deref().hash(&mut hasher);
    }
    hasher.finish()
}

/// Extracts the executable basename from the user's login shell path, falling back to `"shell"`.
pub(super) fn default_shell_label() -> String {
    let shell_path = LocalPtySessionBackend::default_login_shell();
    shell_path
        .rsplit('/')
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or("shell")
        .to_string()
}

/// OS-level window activation outcome after focusing a Session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FocusActivationAction {
    /// Leave OS foreground focus unchanged (background/headless control call).
    None,
    /// Raise and activate OwO Mux's main window.
    ActivateOwOMuxWindow,
    /// Raise and activate the paired external macOS application for this Session.
    ActivateExternalApp(SessionId),
}

/// Resolved routing outcome when focusing a `--surface`-targeted external app Session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ExternalAppSurfaceFocusRoute {
    /// Open or focus the corresponding `owo-ui://` webview Session.
    OpenWebView(OwOUiWebViewTarget),
    /// `owo` CLI is absent: open a local PTY pre-typed with the `brew install` command.
    PretypeBrewInstall(&'static str),
}

/// Resolves whether focusing a `--surface`-targeted external app opens its webview or falls back to pre-typed `brew install`.
pub(super) fn resolve_external_app_surface_focus_route(
    target: OwOUiWebViewTarget,
    owo_cli_installed: bool,
) -> ExternalAppSurfaceFocusRoute {
    if owo_cli_installed {
        ExternalAppSurfaceFocusRoute::OpenWebView(target)
    } else {
        ExternalAppSurfaceFocusRoute::PretypeBrewInstall(OWO_CLI_BREW_INSTALL_COMMAND)
    }
}

/// Resolves whether a focus transition should leave OS focus alone, raise OwO Mux, or raise the active external app.
pub(super) fn resolve_focus_activation_action(
    controller: &CockpitController,
    activate: bool,
) -> FocusActivationAction {
    if !activate {
        return FocusActivationAction::None;
    }
    match controller.active_session_id() {
        Some(active_id)
            if controller
                .session(active_id)
                .and_then(|session| session.external_app.as_ref())
                .is_some_and(|target| !target.is_headless_surface()) =>
        {
            FocusActivationAction::ActivateExternalApp(active_id)
        }
        _ => FocusActivationAction::ActivateOwOMuxWindow,
    }
}

/// Resolves whether closing a Session should raise the fallback external app Session.
pub(super) fn resolve_close_fallback_activation_action(
    controller: &CockpitController,
    was_active: bool,
    activate_fallback: bool,
) -> Option<SessionId> {
    if !was_active {
        return None;
    }
    match resolve_focus_activation_action(controller, activate_fallback) {
        FocusActivationAction::ActivateExternalApp(id) => Some(id),
        FocusActivationAction::None | FocusActivationAction::ActivateOwOMuxWindow => None,
    }
}

/// Direction for stepping focus across Sessions via keyboard shortcuts (`Cmd+Up`/`Cmd+Down` or `Cmd+Option+Up`/`Cmd+Option+Down`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionSwitchDirection {
    /// Focus the previous Session in Sidebar order, wrapping from the first Session to the last.
    Previous,
    /// Focus the next Session in Sidebar order, wrapping from the last Session to the first.
    Next,
}

/// Resolves a keyboard shortcut to a `SessionSwitchDirection`, accepting `Cmd+Up`/`Cmd+Down`
/// and `Cmd+Option+Up`/`Cmd+Option+Down` while rejecting unrelated modifiers and keys.
pub(super) fn resolve_session_switch_shortcut(
    key: &str,
    modifiers: KeyModifiers,
) -> Option<SessionSwitchDirection> {
    if !modifiers.platform || modifiers.control || modifiers.shift {
        return None;
    }
    match key {
        "up" => Some(SessionSwitchDirection::Previous),
        "down" => Some(SessionSwitchDirection::Next),
        _ => None,
    }
}

/// Collects all active user Session IDs targeted by Session Tracker's Clear All Sessions action,
/// excluding hidden `is_helper` Sessions and the `SessionTracker` built-in WebView itself.
pub(super) fn clearable_user_session_ids(controller: &CockpitController) -> Vec<SessionId> {
    controller
        .sessions()
        .iter()
        .filter(|session| {
            !session.is_helper
                && session.built_in_webview != Some(MuxBuiltInSurface::SessionTracker)
        })
        .map(|session| session.id)
        .collect()
}

/// Closes every Session ID in `session_ids` via `close_session`, continuing on errors and returning the first error string.
pub(super) fn close_session_batch<F>(
    session_ids: Vec<SessionId>,
    mut close_session: F,
) -> Option<String>
where
    F: FnMut(SessionId) -> Result<(), CoreError>,
{
    let mut first_error = None;
    for session_id in session_ids {
        if let Err(err) = close_session(session_id)
            && first_error.is_none()
        {
            first_error = Some(err.to_string());
        }
    }
    first_error
}

/// Applies `direction` to `runtime`, focusing the previous or next Session with wraparound.
pub(super) fn apply_session_switch_direction<S: SessionBackend, T: TerminalBackend>(
    runtime: &mut CockpitRuntime<S, T>,
    direction: SessionSwitchDirection,
) -> Option<SessionId> {
    match direction {
        SessionSwitchDirection::Previous => runtime.focus_previous_session(),
        SessionSwitchDirection::Next => runtime.focus_next_session(),
    }
}

/// Returns `true` when at least one live Session in `controller` displays a yellow or red breathing outline.
pub(super) fn controller_any_session_needs_attention(controller: &CockpitController) -> bool {
    let active_id = controller.active_session_id();
    controller.sessions().iter().any(|session| {
        let is_active = active_id == Some(session.id);
        matches!(session.status, SessionStatus::Error)
            || session.unread_attention
            || (!is_active && matches!(session.status, SessionStatus::NeedsAttention))
    })
}

/// Returns `true` when at least one live Session in `controller` has `SessionIndicator::Recording` active.
pub(super) fn controller_any_session_recording(controller: &CockpitController) -> bool {
    controller
        .sessions()
        .iter()
        .any(|session| matches!(session.indicator, owo_mux_core::SessionIndicator::Recording))
}

impl CockpitShell {
    /// Returns `true` when at least one live Session displays a yellow (unfocused `NeedsAttention` / `unread_attention`) or red (`Error`) breathing outline.
    pub(super) fn any_session_needs_attention(&self) -> bool {
        controller_any_session_needs_attention(self.runtime.controller())
    }

    /// Returns `true` when at least one live Session has `SessionIndicator::Recording` active (`0 Hz` idle when `false`).
    pub(super) fn any_session_recording(&self) -> bool {
        controller_any_session_recording(self.runtime.controller())
    }

    /// Returns `true` when at least one live Session requires the 20 Hz sidebar breathing timer (attention outline or recording indicator).
    pub(super) fn any_session_breathing(&self) -> bool {
        self.any_session_needs_attention() || self.any_session_recording()
    }

    /// Returns `true` when at least one adopted PTY Session tracks an external app OS `pid` (0 Hz check when `false`).
    pub(super) fn has_pid_tracked_adopted_session(&self) -> bool {
        !self.sim_mode
            && self.runtime.controller().sessions().iter().any(|session| {
                session.is_adopted_external_app()
                    && session
                        .external_app
                        .as_ref()
                        .and_then(|target| target.pid)
                        .is_some()
            })
    }

    /// Checks OS PID liveness for adopted PTY external apps and restores any whose external process exited.
    pub(super) fn reconcile_dead_adopted_external_apps(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.has_pid_tracked_adopted_session() {
            self.adopted_pid_check_next_ms = None;
            return false;
        }
        let released = self
            .runtime
            .release_dead_adopted_external_apps(macos_window::is_process_alive);
        if released.is_empty() {
            return false;
        }
        self.sync_stage_rect_sessions();
        self.persist_sessions_now();
        self.notify_panels(
            PanelDirtyMask::SIDEBAR
                .union(PanelDirtyMask::TERMINAL)
                .union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
        self.reschedule_deadline_timer(cx);
        true
    }

    /// Adopts newly discovered local/remote `tmux` panes in saved order (rolling back on bind failure) and pumps all Session events at `now_ms`.
    pub(super) fn poll_and_adopt_remote_events(
        &mut self,
        now_ms: u64,
    ) -> Result<PumpOutcome, CoreError> {
        let active_before = self.runtime.controller().active_session_id();
        let mut outcome = PumpOutcome::default();
        let ReconcileDiscoveredOutcome {
            adopted_any,
            pruned_any,
            adopted_linked_ticket,
            spawned_fallback_shell,
            mut first_error,
            restored_custom_buddies,
        } = reconcile_discovered_panes_into_runtime(
            &mut self.runtime,
            &mut self.buddies.controller,
            &mut self.pending_remote_sessions,
            &mut self.live_saved_session_slots,
            self.user_reordered_sessions,
            self.user_switched_session,
            &mut self.pruned_remote_hosts,
            &mut self.saved_remote_roster_hosts,
            &mut self.dismissed_remote_panes,
            &mut self.unadopted_remote_panes,
            &mut self.startup_fallback_shell_pending,
            &mut self.next_session_label_number,
        );
        for (session_id, custom_id) in restored_custom_buddies {
            if let Some(character) = self.resolve_custom_or_pack_character(&custom_id) {
                self.buddies
                    .controller
                    .set_custom_character_override(session_id, character);
            }
        }

        if adopted_linked_ticket {
            self.sync_tickets_to_controller();
        }
        if adopted_any || pruned_any || spawned_fallback_shell {
            outcome.chrome_dirty = true;
            self.sync_helper_session_ids();
            self.tickets.rebuild_grouped(self.runtime.controller());
            self.persist_sessions_now();
        }
        if self.runtime.controller().active_session_id() != active_before {
            outcome.active_terminal_dirty = true;
            if active_before.is_none() && (adopted_any || spawned_fallback_shell) {
                self.pending_terminal_focus = true;
            }
        }

        self.runtime
            .set_helper_prioritized(self.is_docked_helper_visible());
        match self.runtime.pump_events_detailed_at(now_ms) {
            Ok(pumped) => {
                outcome.active_terminal_dirty |= pumped.active_terminal_dirty;
                outcome.helper_terminal_dirty |= pumped.helper_terminal_dirty;
                outcome.chrome_dirty |= pumped.chrome_dirty;
                if pumped.chrome_dirty {
                    self.sync_helper_session_ids();
                }
                outcome.background_output |= pumped.background_output;
                outcome.pty_bytes_processed = outcome
                    .pty_bytes_processed
                    .saturating_add(pumped.pty_bytes_processed);
                if pumped.pty_bytes_processed > 0 {
                    outcome.last_vt_parse_us = pumped.last_vt_parse_us;
                }
            }
            Err(err) => {
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
        }

        if self.poll_local_claude_hook_telemetry(now_ms) {
            outcome.chrome_dirty = true;
        }

        match first_error {
            Some(err) => Err(err),
            None => Ok(outcome),
        }
    }

    /// Returns live remote `tmux` panes that were left unattached so the Session Tracker can list and attach them on demand.
    pub fn unadopted_remote_panes(&self) -> &[DiscoveredRemotePane] {
        &self.unadopted_remote_panes
    }

    /// Attaches an unadopted live remote `tmux` pane by `(host_id, pane_id)`, clearing any dismissed entry and persisting state.
    pub fn attach_unadopted_remote_pane(
        &mut self,
        host_id: &HostId,
        pane_id: &str,
        cx: &mut Context<Self>,
    ) -> Result<SessionId, CoreError> {
        let session_id = attach_unadopted_remote_pane_in_runtime(
            &mut self.runtime,
            &mut self.unadopted_remote_panes,
            &mut self.dismissed_remote_panes,
            host_id,
            pane_id,
        )?;
        if host_id != self.runtime.local_host_id() {
            self.saved_remote_roster_hosts.insert(host_id.clone());
        }
        self.startup_fallback_shell_pending = false;
        self.user_switched_session = true;
        bump_next_session_label_number(
            &mut self.next_session_label_number,
            self.runtime.controller().sessions().len(),
        );
        if let Err(err) = self.runtime.focus_session(session_id) {
            eprintln!("owo-mux failed to focus reattached remote session {session_id}: {err}");
        }
        self.dismiss_transient_overlays(cx);
        if !is_built_in_surface_active(self.runtime.controller(), MuxBuiltInSurface::Ambient)
            && self.ambient_sliver.clear_preview()
        {
            self.notify_panels(PanelDirtyMask::AMBIENT, cx);
        }
        self.center_terminal_pane.update(cx, |pane, _| {
            pane.last_pointer_position = None;
            pane.snapshot_dirty = true;
            pane.scroll.reset();
            pane.clear_ime_marked_text();
        });
        self.last_error = None;
        self.last_toasted_error = None;
        if let Some(active_id) = self.runtime.controller().active_session_id()
            && self.toasts.dismiss_for_session(active_id)
        {
            self.reschedule_deadline_timer(cx);
        }
        self.persist_sessions_now();
        self.sync_active_session_repo(cx);
        self.sync_tickets_to_controller();
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();
        Ok(session_id)
    }

    /// Flushes all pending persistence writes synchronously during `on_app_quit` and marks shutdown persistence complete.
    pub(crate) fn persist_sessions_on_quit(&mut self) {
        if self.persisted_on_shutdown {
            self.persistence_worker.flush_and_join();
            if let Some(bridge) = self.terminal_bridge.as_mut() {
                bridge.shutdown_and_join();
            }
            return;
        }
        self.persist_sessions_now();
        self.persistence_worker.flush_and_join();
        self.persisted_on_shutdown = true;
        if let Some(bridge) = self.terminal_bridge.as_mut() {
            bridge.shutdown_and_join();
        }
    }

    /// Serializes and enqueues the current open Sessions (plus still-unadopted remote metadata) to `sessions.json` on the coalescing E-core writer.
    pub(super) fn persist_sessions_now(&mut self) {
        self.last_sessions_cwd_hash = self.sessions_cwd_hash();
        self.sessions_cwd_dirty_since_ms = None;
        let Some(path) = self.sessions_state_path.as_deref() else {
            return;
        };
        let backend = self.runtime.session_backend();
        let state = capture_persisted_sessions_preserving_order(
            self.runtime.controller(),
            &self.buddies.controller,
            &self.pending_remote_sessions,
            &self.live_saved_session_slots,
            |session_id| backend.session_tmux_pane_id(session_id),
        )
        .with_sidebar_mode(self.sidebar_mode)
        .with_dismissed_remote_panes(self.dismissed_remote_panes.clone());
        let payload = serialize_sessions_state(&state);
        self.persistence_worker.enqueue(path.to_path_buf(), payload);
    }

    /// Serializes and enqueues the closed-session history list to `session-history.json` on the coalescing E-core writer.
    pub(super) fn persist_session_history_now(&self) {
        if !self.session_history_persist_enabled {
            return;
        }
        let Some(path) = self.session_history_path.as_deref() else {
            return;
        };
        let payload = serialize_session_history(&self.session_history);
        self.persistence_worker.enqueue(path.to_path_buf(), payload);
    }

    /// Records a newly closed Session into `session_history`, enqueues `session-history.json` on the coalescing E-core writer,
    /// and refreshes any active `owo-mux://session-tracker` WebView Session so external closes stay live.
    pub(super) fn record_closed_session_history(&mut self, entry: SessionHistoryEntry) {
        self.session_history.record(entry);
        self.persist_session_history_now();
        self.refresh_open_session_tracker();
    }

    /// Marks persisted session state dirty when any live Session's working directory or title changes.
    /// Fingerprints the persisted Session fields, including whether each tmux pane has bound yet.
    pub(super) fn sessions_cwd_hash(&self) -> u64 {
        let backend = self.runtime.session_backend();
        compute_sessions_cwd_hash(self.runtime.controller(), |id| {
            backend.session_tmux_pane_id(id).is_some()
        })
    }

    pub(super) fn check_sessions_cwd_dirty(&mut self, now_ms: u64) -> bool {
        let next_hash = self.sessions_cwd_hash();
        if next_hash != self.last_sessions_cwd_hash {
            self.last_sessions_cwd_hash = next_hash;
            if self.sessions_cwd_dirty_since_ms.is_none() {
                self.sessions_cwd_dirty_since_ms = Some(now_ms);
            }
            return true;
        }
        false
    }

    /// Flushes debounced working-directory and title changes to `sessions.json` once `SESSIONS_CWD_SAVE_DEBOUNCE_MS` has elapsed.
    pub(super) fn flush_debounced_sessions_if_due(&mut self, now_ms: u64) {
        if let Some(dirty_since) = self.sessions_cwd_dirty_since_ms
            && now_ms >= dirty_since
            && now_ms - dirty_since >= SESSIONS_CWD_SAVE_DEBOUNCE_MS
        {
            self.persist_sessions_now();
        }
    }

    /// Spawns a new interactive login shell Session on the local Host and focuses it.
    pub(crate) fn spawn_new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let label_number = self.next_session_label_number;
        let title = format!("{} #{label_number}", default_shell_label());
        let result = self.runtime.spawn_local_session(title, None);
        self.finish_session_spawn(result, window, cx);
    }

    /// Spawns a new interactive Session on the active Session's Host when registered, or falls back to the local Host.
    pub(crate) fn spawn_new_session_on_active_or_default_host(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_host = crate::panels::resolve_default_spawn_host(self.runtime.controller());
        let local_host_id = self.runtime.local_host_id().clone();
        match target_host {
            Some(host_id) if host_id != local_host_id => {
                self.spawn_new_session_on_host(host_id, window, cx);
            }
            _ => self.spawn_new_session(window, cx),
        }
    }

    /// Closes an errored Session and spawns a replacement Session on the same Host.
    pub(crate) fn retry_errored_session(
        &mut self,
        session_id: SessionId,
        host_id: HostId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_session_by_id(session_id, window, cx);
        if host_id == *self.runtime.local_host_id() {
            self.spawn_new_session(window, cx);
        } else {
            self.spawn_new_session_on_host(host_id, window, cx);
        }
    }

    /// Spawns a new interactive Session on the specified `host_id` (local or remote SSH) and focuses it.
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

    /// Spawns a fresh persistent `"OwO Helper"` session on the local host without stealing center-stage focus,
    /// returning the new `SessionId` on success.
    pub(super) fn spawn_docked_helper_session_inner(&mut self) -> Result<SessionId, CoreError> {
        let local_host_id = self.runtime.local_host_id().clone();
        let Some(local_host) = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .find(|host| host.id == local_host_id)
            .cloned()
        else {
            return Err(CoreError::InvalidConfig {
                key: "local_host".to_string(),
                message: format!("unknown local host `{local_host_id}`"),
            });
        };
        let fallback_agent = self.tickets.resolved_default_agent();
        let (helper_agent, helper_model) = resolve_helper_agent_and_model(
            &self.tickets.config,
            &self.shared_defaults,
            &fallback_agent,
        );
        let login_shell = LocalPtySessionBackend::default_login_shell();
        let owo_cli_binary = resolve_owo_cli_binary();
        let (profile_id, spawn_command) = resolve_helper_session_spawn_command(
            &self.tickets.config.agents,
            &helper_agent,
            helper_model,
            self.tickets.config.helper_effort.as_deref(),
            owo_cli_binary.as_deref(),
            self.app_settings.dangerously_skip_permissions,
            &local_host,
            &login_shell,
        );
        let previous_active = self.runtime.controller().active_session_id();
        let session_id = self.runtime.spawn_session(
            &local_host_id,
            "OwO Helper".to_string(),
            spawn_command.program,
            spawn_command.args,
            spawn_command.working_directory,
        )?;
        finalize_docked_helper_spawn(&mut self.runtime, session_id, profile_id, previous_active);
        self.sync_helper_session_ids();
        self.persist_sessions_now();
        Ok(session_id)
    }

    /// Ensures a persistent `"OwO Helper"` session is running for the docked Right Panel without changing
    /// the center-stage active session, returning its `SessionId`.
    pub(crate) fn ensure_docked_helper_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SessionId> {
        self.ensure_docked_helper_session_inner(Some(window), cx)
    }

    /// Shared docked helper session ensure helper usable with or without a live GPUI `Window`.
    pub(super) fn ensure_docked_helper_session_inner(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Option<SessionId> {
        if let Some(active_id) = self.runtime.controller().active_session_id()
            && self.coupled_driver_context_for_session(active_id).is_some()
        {
            let driver_id = self.ensure_coupled_driver_for_session(active_id, cx)?;
            if let Some(window) = window {
                self.focus_docked_helper_pane(window, cx);
            }
            self.sync_terminal_drop_bridge_acceptance(cx);
            self.notify_panels(
                PanelDirtyMask::RIGHT_DRAWER
                    .union(PanelDirtyMask::TERMINAL)
                    .union(PanelDirtyMask::SIDEBAR),
                cx,
            );
            return Some(driver_id);
        }
        let helper_id = if let Some(existing_id) = self.runtime.controller().global_helper_session_id() {
            existing_id
        } else {
            match self.spawn_docked_helper_session_inner() {
                Ok(session_id) => {
                    self.helper_terminal_pane
                        .update(cx, |pane, _| pane.reset_for_session_change());
                    self.last_error = None;
                    session_id
                }
                Err(err) => {
                    if let Some(window) = window {
                        self.focus_center_terminal(window, cx);
                    }
                    self.set_last_error("cockpit.sessions", err.to_string());
                    cx.notify();
                    return None;
                }
            }
        };
        if let Some(window) = window {
            self.focus_docked_helper_pane(window, cx);
        }
        self.sync_terminal_drop_bridge_acceptance(cx);
        self.notify_panels(
            PanelDirtyMask::RIGHT_DRAWER
                .union(PanelDirtyMask::TERMINAL)
                .union(PanelDirtyMask::SIDEBAR),
            cx,
        );
        Some(helper_id)
    }

    /// Starts a fresh `"OwO Helper"` session inside the docked Right Panel, closing any existing Helper session first.
    pub(crate) fn restart_helper_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.restart_helper_session_inner(Some(window), cx);
    }

    /// Shared docked helper restart helper usable with or without a live GPUI `Window`.
    pub(super) fn restart_helper_session_inner(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Option<SessionId> {
        self.restart_coupled_or_global_helper_session_inner(window, cx)
    }

    /// Routes keyboard focus into the docked Right Panel OwO Helper PTY via its native GPUI `FocusHandle`
    /// without stealing center-stage selection, lazily starting a coupled Agent Driver on first focus (`#698`).
    pub(crate) fn focus_docked_helper_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_docked_helper_visible() {
            self.focus_center_terminal(window, cx);
            return;
        }
        if self.runtime.controller().helper_session_id().is_none()
            && let Some(active_id) = self.runtime.controller().active_session_id()
            && self.coupled_driver_context_for_session(active_id).is_some()
        {
            let _ = self.ensure_coupled_driver_for_session(active_id, cx);
        }
        if self.runtime.controller().helper_session_id().is_none() {
            self.focus_center_terminal(window, cx);
            return;
        }
        self.helper_terminal_pane
            .read(cx)
            .focus_handle()
            .focus(window);
        let _ = macos_window::ensure_window_first_responder(window);
        self.notify_panels(
            PanelDirtyMask::RIGHT_DRAWER.union(PanelDirtyMask::TERMINAL),
            cx,
        );
    }

    /// Clears target-bound sidebar overlays (`sidebar_context_menu`) whose target
    /// Session or Folder no longer exists so stale overlays cannot disable terminal IME input.
    pub(super) fn prune_stale_target_overlays(&mut self) {
        let controller = self.runtime.controller();
        if let Some((target, _)) = &self.sidebar_context_menu {
            let still_valid = match target {
                SidebarContextMenuTarget::PanelBackground
                | SidebarContextMenuTarget::QuickOpenLauncher => true,
                SidebarContextMenuTarget::Session(session_id) => {
                    controller.session(*session_id).is_some()
                }
                SidebarContextMenuTarget::Folder(folder_id) => {
                    controller.folder(folder_id).is_some()
                }
            };
            if !still_valid {
                self.sidebar_context_menu = None;
            }
        }
    }

    /// Returns `true` when the Right Drawer is open and showing either the Global `OwO Helper`
    /// tile (Native PTY mode) or the Brass+Brass Coupled Browser Driver terminal (`#679`).
    pub(super) fn is_docked_helper_visible(&self) -> bool {
        self.runtime
            .controller()
            .active_right_drawer_tab()
            .is_some()
            && (self.active_context_override == Some(ContextPluginId::Helper)
                || !self.center_webview.is_terminal())
    }

    /// Synchronizes the shared `helper_session_ids` set read by `control.sock` `LOCAL_PEERPID` peer classification.
    pub(super) fn sync_helper_session_ids(&self) {
        let active_helpers = self.runtime.controller().helper_session_ids();
        match self.helper_session_ids.lock() {
            Ok(mut guard) => *guard = active_helpers,
            Err(_) => {
                eprintln!("owo-mux helper_session_ids lock poisoned; peer auth will fail closed");
            }
        }
    }

    /// Completes UI bookkeeping after a Session spawn attempt, advancing the label counter and focusing the terminal on success or surfacing `last_error`.
    pub(super) fn finish_session_spawn(
        &mut self,
        result: Result<SessionId, CoreError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_session_spawn_with_optional_window(result, Some(window), cx);
    }

    /// Completes UI bookkeeping after a Session spawn attempt, supporting both windowed GPUI callers and headless WebView IPC actions (`RULE-027`).
    pub(super) fn finish_session_spawn_with_optional_window(
        &mut self,
        result: Result<SessionId, CoreError>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.sidebar_rename = None;
        self.sidebar_context_menu = None;
        match result {
            Ok(session_id) => {
                if let Some(host_id) = self
                    .runtime
                    .controller()
                    .session(session_id)
                    .map(|session| session.host_id.clone())
                    && &host_id != self.runtime.local_host_id()
                {
                    self.saved_remote_roster_hosts.insert(host_id);
                }
                if let Some(next_number) = self.next_session_label_number.checked_add(1) {
                    self.next_session_label_number = next_number;
                }
                self.last_error = None;
                self.center_terminal_pane.update(cx, |pane, _| {
                    pane.snapshot_dirty = true;
                    pane.scroll.reset();
                });
                self.user_switched_session = true;
                self.persist_sessions_now();
                self.sync_stage_rect_sessions();
                self.sync_active_session_repo(cx);
                self.sync_system_monitor_poll_lifecycle(cx);
                self.sync_terminal_bridge(self.elapsed_ms());
                self.sync_center_stage_to_active_session(cx);
                if let Some(window) = window {
                    self.focus_center_terminal(window, cx);
                } else {
                    self.pending_terminal_focus = true;
                    self.notify_panels(
                        PanelDirtyMask::SIDEBAR
                            .union(PanelDirtyMask::TERMINAL)
                            .union(PanelDirtyMask::SHELL_CHROME),
                        cx,
                    );
                }
                self.reschedule_deadline_timer_if_sooner(cx);
            }
            Err(err) => {
                self.set_last_error("cockpit.sessions", err.to_string());
            }
        }
        cx.notify();
    }

    /// Closes `session_id`, prunes orphaned Buddy overrides, persists sessions, refreshes Tickets Panel links and active repo state, and focuses a fallback external app when closing the active Session interactively (`RULE-027`).
    pub(super) fn close_session_inner(
        &mut self,
        session_id: SessionId,
        window: Option<&mut Window>,
        activate_fallback: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        self.sidebar_rename = None;
        self.sidebar_context_menu = None;
        self.sidebar_drag = None;
        self.close_button_hold = None;
        self.dismiss_artifact_hover_preview_internal();
        let was_active = self.runtime.controller().active_session_id() == Some(session_id);
        let was_kanban = self
            .runtime
            .controller()
            .session(session_id)
            .is_some_and(|session| session.built_in_webview == Some(MuxBuiltInSurface::Kanban));
        if self
            .runtime
            .controller()
            .session(session_id)
            .is_some_and(|session| session.built_in_webview == Some(MuxBuiltInSurface::Ambient))
            && self.ambient_sliver.clear_preview()
        {
            self.notify_panels(PanelDirtyMask::AMBIENT, cx);
        }
        let was_system_monitor =
            self.runtime
                .controller()
                .session(session_id)
                .is_some_and(|session| {
                    session.built_in_webview == Some(MuxBuiltInSurface::SystemMonitor)
                });
        let local_host_id = self.runtime.local_host_id().clone();
        let closed_history_entry = capture_closed_session_history_entry(
            self.runtime.controller(),
            &self.buddies.controller,
            session_id,
            current_epoch_ms(),
            |id| {
                let is_remote = self
                    .runtime
                    .controller()
                    .session(id)
                    .is_some_and(|session| session.host_id != local_host_id);
                is_remote
                    .then(|| self.runtime.session_backend().session_tmux_pane_id(id))
                    .flatten()
            },
        );
        let closed_pane_info = self.runtime.session_backend().session_pane_info(session_id);
        let paired_coupled_driver = self.runtime.unbind_coupled_driver(session_id);
        let close_result = self.runtime.close_session(session_id);
        let removed_from_controller = self.runtime.controller().session(session_id).is_none();
        if removed_from_controller && let Some(driver_id) = paired_coupled_driver {
            if let Err(err) = self.close_session_inner(driver_id, None, false, cx) {
                eprintln!(
                    "owo-mux failed to tear down coupled Agent PTY {driver_id} for closed session {session_id}: {err}"
                );
            }
            self.sync_helper_session_ids();
        }
        self.buddies
            .controller
            .prune_closed_sessions(self.runtime.controller().sessions());
        if removed_from_controller {
            self.claude_hook_seen_by_session.remove(&session_id);
            if let Some(home) = std::env::var_os("HOME").filter(|raw| !raw.is_empty()) {
                remove_claude_hook_telemetry_from_home(Path::new(&home), session_id.raw());
            }
            if was_kanban {
                self.selected_kanban_ticket_id = None;
            }
            if was_system_monitor {
                self.clear_system_monitor_state();
            }
            if self.in_flight_artifact_probe_session == Some(session_id) {
                self.artifact_probe_generation = self.artifact_probe_generation.saturating_add(1);
                self.in_flight_artifact_probe_session = None;
                self.artifact_probe_task = None;
            }
            if let Some(entry) = closed_history_entry {
                self.record_closed_session_history(entry);
            }
            record_closed_remote_pane(
                &local_host_id,
                closed_pane_info,
                &mut self.dismissed_remote_panes,
                &mut self.saved_remote_roster_hosts,
                &mut self.unadopted_remote_panes,
            );
            self.live_saved_session_slots.remove(&session_id);
            if self.toasts.dismiss_for_session(session_id) {
                self.reschedule_deadline_timer(cx);
            }
            self.center_terminal_pane.update(cx, |pane, _| {
                pane.snapshot_dirty = true;
                pane.scroll.reset();
                if was_active {
                    pane.selection.clear();
                }
            });
            self.center_webview.evict_session(session_id);
            self.user_switched_session = true;
            self.sync_center_stage_to_active_session(cx);
            self.sync_coupled_agent_driver_for_browser_session(cx);
            self.persist_sessions_now();
            self.sync_stage_rect_sessions();
            self.sync_active_session_repo(cx);
            self.sync_system_monitor_poll_lifecycle(cx);
            self.sync_tickets_to_controller();
            if was_active
                && self
                    .runtime
                    .controller()
                    .is_panel_visible(PanelSlot::Artifact)
            {
                self.reconcile_active_session_artifacts(false, cx);
            }
            self.sync_terminal_bridge(self.elapsed_ms());
            if self.terminal_bridge.is_some() {
                self.reschedule_deadline_timer_if_sooner(cx);
            }
            if was_active {
                if let Some(win) = window {
                    self.sync_stage_rect_from_window(win);
                }
                if let Some(active_id) = resolve_close_fallback_activation_action(
                    self.runtime.controller(),
                    was_active,
                    activate_fallback,
                ) {
                    self.activate_external_app_for_session(active_id);
                }
            }
        }
        match close_result {
            Ok(()) => {
                self.last_error = None;
                Ok(())
            }
            Err(err) => {
                self.set_last_error("cockpit.sessions", err.to_string());
                Err(err)
            }
        }
    }

    /// Handles interactive UI requests to close `session_id` (`⌘W` or Sidebar context menu `Close`).
    ///
    /// Closes `session_id` immediately without opening a blocking confirmation modal.
    /// Sidebar `×` uses `begin_close_session_button_press` / `finish_close_session_button_release`,
    /// where `app_settings.confirm_close_session` controls hold-to-close vs single-click close.
    pub(crate) fn close_session_by_id(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.runtime.controller().session(session_id).is_some() {
            let _ = self.close_session_inner(session_id, Some(window), true, cx);
            cx.notify();
        }
    }

    /// Closes every Session assigned to `folder_id` and removes the folder cleanly, persisting `sessions.json`.
    pub(crate) fn close_folder_by_id(
        &mut self,
        folder_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.runtime.controller().folder(folder_id).is_none() {
            return;
        }
        self.close_button_hold = None;
        let member_ids: Vec<SessionId> = self
            .runtime
            .controller()
            .sessions()
            .iter()
            .filter(|session| session.folder_id.as_deref() == Some(folder_id))
            .map(|session| session.id)
            .collect();
        for session_id in member_ids {
            let _ = self.close_session_inner(session_id, Some(window), true, cx);
        }
        if self.runtime.controller().folder(folder_id).is_some() {
            let _ = self.runtime.delete_folder(folder_id);
            self.persist_sessions_now();
        }
        cx.notify();
    }

    /// Runs shared UI bookkeeping after focusing a Session, syncing stage rect, activating external apps when requested, dismissing transient overlays, and persisting only when active focus changed.
    pub(super) fn finish_session_focus_change(
        &mut self,
        active_changed: bool,
        window: Option<&mut Window>,
        activate_external_app: bool,
        cx: &mut Context<Self>,
    ) {
        self.last_error = None;
        self.last_toasted_error = None;
        let was_terminal = self.center_webview.is_terminal();
        let artifact_closed = self.center_webview.active_view().artifact_path().is_some()
            && self.center_webview.show_terminal();
        self.sync_center_stage_to_active_session(cx);
        self.sync_coupled_agent_driver_for_browser_session(cx);
        if artifact_closed || !was_terminal || !self.center_webview.is_terminal() {
            self.notify_panels(
                PanelDirtyMask::SIDEBAR
                    .union(PanelDirtyMask::TERMINAL)
                    .union(PanelDirtyMask::SHELL_CHROME),
                cx,
            );
        }
        self.dismiss_transient_overlays(cx);
        self.sync_terminal_drop_bridge_acceptance(cx);
        if active_changed
            && !is_built_in_surface_active(self.runtime.controller(), MuxBuiltInSurface::Ambient)
            && self.ambient_sliver.clear_preview()
        {
            self.notify_panels(PanelDirtyMask::AMBIENT, cx);
        }
        self.center_terminal_pane.update(cx, |pane, _| {
            pane.last_pointer_position = None;
            pane.snapshot_dirty = true;
            pane.scroll.reset();
            pane.clear_ime_marked_text();
        });
        if let Some(active_id) = self.runtime.controller().active_session_id()
            && self.toasts.dismiss_for_session(active_id)
        {
            self.reschedule_deadline_timer(cx);
        }
        self.user_switched_session = true;
        if active_changed {
            self.persist_sessions_now();
            if self
                .runtime
                .controller()
                .is_panel_visible(PanelSlot::Artifact)
            {
                self.reconcile_active_session_artifacts(false, cx);
            }
        }
        self.sync_stage_rect_sessions();
        self.sync_active_session_repo(cx);
        if active_changed {
            self.reload_status_bar_for_active_session(cx);
        }
        self.sync_system_monitor_poll_lifecycle(cx);
        self.sync_terminal_bridge(self.elapsed_ms());
        if self.terminal_bridge.is_some() {
            self.reschedule_deadline_timer_if_sooner(cx);
        }
        if let Some(window) = window {
            self.focus_center_terminal(window, cx);
            self.sync_stage_rect_from_window(window);
        }
        if let FocusActivationAction::ActivateExternalApp(active_id) =
            resolve_focus_activation_action(self.runtime.controller(), activate_external_app)
        {
            self.activate_external_app_for_session(active_id);
        }
    }

    /// Focuses `session_id`, marks the terminal snapshot dirty, syncs the active repository, and returns keyboard focus to the terminal (or activates the external app for External App Sessions).
    pub(crate) fn focus_session_by_id(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_session_by_id_with_activation(session_id, true, window, cx);
    }

    /// Focuses `session_id` with explicit control over whether an External App Session activates its macOS app immediately.
    pub(super) fn focus_session_by_id_with_activation(
        &mut self,
        session_id: SessionId,
        activate_external_app: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_active = self.runtime.controller().active_session_id();
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        if let Err(err) = self.runtime.focus_session(session_id) {
            self.sidebar_rename = None;
            self.sidebar_context_menu = None;
            self.set_last_error("cockpit.sessions", err.to_string());
        } else if let Some(surface_target) = self
            .runtime
            .controller()
            .session(session_id)
            .and_then(|session| session.external_app.as_ref())
            .and_then(|ext| ext.surface.clone())
        {
            if let Err(err) =
                self.open_external_app_surface_target(session_id, surface_target, Some(window), cx)
            {
                self.finish_session_focus_change(
                    previous_active != Some(session_id),
                    Some(window),
                    false,
                    cx,
                );
                self.set_last_error("cockpit.sessions", err.to_string());
            }
        } else {
            let active_changed = previous_active != Some(session_id);
            self.finish_session_focus_change(
                active_changed,
                Some(window),
                activate_external_app,
                cx,
            );
            if !active_changed && let Err(err) = self.center_webview.reload_if_owo_ui_offline() {
                self.set_last_error("cockpit.sessions", err.to_string());
            }
        }
        cx.notify();
    }

    /// Publishes the live Session registry and active selection into `stage_rect_hub` for zero-polling `watch-stage` subscribers.
    pub(super) fn sync_stage_rect_sessions(&self) {
        self.sync_helper_session_ids();
        let controller = self.runtime.controller();
        self.stage_rect_hub.update_sessions(
            controller.active_session_id(),
            controller
                .sessions()
                .iter()
                .map(|session| (session.id, session.external_app.clone())),
        );
    }

    /// Queries AppKit window metrics and OS frontmost app and pushes them atomically into `stage_rect_hub`.
    pub(super) fn sync_stage_rect_from_window(&self, window: &Window) {
        let metrics = macos_window::query_window_stage_metrics(window);
        let frontmost = macos_window::query_frontmost_application();
        self.stage_rect_hub
            .update_window_and_frontmost(metrics, frontmost);
    }

    /// Records the center stage's GPUI window-local bounds into `stage_rect_hub` and syncs drop acceptance.
    pub(crate) fn record_stage_local_bounds(&self, bounds: Bounds<Pixels>, cx: &App) {
        let local_bounds = macos_window::StageLocalBounds {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width: f32::from(bounds.size.width),
            height: f32::from(bounds.size.height),
        };
        self.stage_rect_hub.update_stage_local_bounds(local_bounds);
        self.sync_terminal_drop_bridge_acceptance(cx);
    }

    /// Records the enclosing `center-terminal-panel` bounds (including the 40px sub-bar) into `terminal_drop_bridge`.
    pub(crate) fn record_center_drop_bounds(&self, bounds: Bounds<Pixels>, cx: &App) {
        let local_bounds = macos_window::StageLocalBounds {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width: f32::from(bounds.size.width),
            height: f32::from(bounds.size.height),
        };
        self.terminal_drop_bridge.set_terminal_bounds(local_bounds);
        self.sync_terminal_drop_bridge_acceptance(cx);
    }

    /// Safely activates/raises the external macOS application paired with `session_id` (no-op in `sim_mode`).
    pub(super) fn activate_external_app_for_session(&mut self, session_id: SessionId) {
        let Some(target) = self
            .runtime
            .controller()
            .session(session_id)
            .and_then(|session| session.external_app.clone())
            .filter(|target| !target.is_headless_surface())
        else {
            return;
        };
        if self.sim_mode {
            #[cfg(any(test, feature = "sim-harness"))]
            self.sim_activated_external_app_sessions.push(session_id);
            return;
        }
        if let Err(err) = macos_window::activate_external_app(&target) {
            self.set_last_error("cockpit.sessions", err);
        }
    }

    /// Toggles non-native borderless full-screen mode on the active display's regular Desktop Space (`Cmd+Shift+F`).
    pub(super) fn toggle_borderless_full_screen(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next_enabled = self.borderless_fullscreen.is_none();
        self.set_borderless_full_screen(next_enabled, window, cx);
    }

    /// Explicitly enters (`true`) or exits (`false`) non-native borderless full-screen mode.
    pub(super) fn set_borderless_full_screen(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sim_mode {
            return;
        }
        if enabled {
            if self.borderless_fullscreen.is_some() {
                return;
            }
            match macos_window::enter_borderless_full_screen(window) {
                Ok(Some(saved)) => {
                    self.borderless_fullscreen = Some(saved);
                    self.last_error = None;
                }
                Ok(None) => {}
                Err(err) => {
                    self.set_last_error("cockpit.sessions", err);
                }
            }
        } else if let Some(saved) = self.borderless_fullscreen.take()
            && let Err(err) = macos_window::exit_borderless_full_screen(window, saved)
        {
            self.set_last_error("cockpit.sessions", err);
        }
        self.sync_stage_rect_from_window(window);
        cx.notify();
    }

    /// Assigns a newly spawned Session into `folder_id` and expands that folder, logging any controller error (`RULE-027`).
    pub(super) fn attach_spawned_session_to_folder(
        &mut self,
        session_id: SessionId,
        folder_id: &str,
    ) {
        if let Err(err) = self.runtime.set_session_folder(session_id, Some(folder_id)) {
            eprintln!("owo-mux failed to assign spawned session to folder {folder_id}: {err}");
        } else if let Err(err) = self.runtime.set_folder_collapsed(folder_id, false) {
            eprintln!("owo-mux failed to expand folder {folder_id}: {err}");
        }
    }

    /// Spawns a new interactive Session on the active/default Host and assigns it directly into `folder_id`.
    pub(crate) fn spawn_new_session_in_folder(
        &mut self,
        folder_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.runtime.controller().folder(folder_id).is_none() {
            return;
        }
        let target_host = crate::panels::resolve_default_spawn_host(self.runtime.controller());
        let local_host_id = self.runtime.local_host_id().clone();
        let label_number = self.next_session_label_number;
        let result = match target_host {
            Some(host_id) if host_id != local_host_id => {
                let title = format!("{host_id} #{label_number}");
                self.runtime
                    .spawn_session(&host_id, title, None, Vec::new(), None)
            }
            _ => {
                let title = format!("{} #{label_number}", default_shell_label());
                self.runtime.spawn_local_session(title, None)
            }
        };
        if let Ok(session_id) = result {
            self.attach_spawned_session_to_folder(session_id, folder_id);
        }
        self.finish_session_spawn(result, window, cx);
    }

    /// Spawns a new coding agent Session from `[agents.<profile_id>]` on the active/default Host
    /// through the login-shell `PATH`-bootstrapped wrapper, optionally assigning it directly into `folder_id`,
    /// recording its canonical `agent_profile`, and persisting `sessions.json`.
    pub(crate) fn spawn_new_agent_session(
        &mut self,
        profile_id: &str,
        folder_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(target_folder_id) = folder_id
            && self.runtime.controller().folder(target_folder_id).is_none()
        {
            return;
        }
        let target_host_id = crate::panels::resolve_default_spawn_host(self.runtime.controller())
            .unwrap_or_else(|| self.runtime.local_host_id().clone());
        let Some(target_host) = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .find(|host| host.id == target_host_id)
            .cloned()
        else {
            self.set_last_error("cockpit.sessions", format!("unknown host `{target_host_id}`"));
            cx.notify();
            return;
        };
        let login_shell = LocalPtySessionBackend::default_login_shell();
        let Some((canonical_profile_id, spawn_command)) = resolve_agent_profile_spawn_command(
            &self.tickets.config.agents,
            profile_id,
            self.app_settings.dangerously_skip_permissions,
            None,
            &target_host,
            &login_shell,
        ) else {
            self.set_last_error("cockpit.sessions", format!("unknown agent profile `{profile_id}`"));
            cx.notify();
            return;
        };
        let label_number = self.next_session_label_number;
        let title = if spawn_command.program.is_none() {
            format!("{} #{label_number}", default_shell_label())
        } else {
            format!("{canonical_profile_id} #{label_number}")
        };
        let result = self.runtime.spawn_session(
            &target_host.id,
            title,
            spawn_command.program,
            spawn_command.args,
            spawn_command.working_directory,
        );
        if let Ok(session_id) = result {
            if let Err(err) = self
                .runtime
                .set_session_agent_profile(session_id, Some(canonical_profile_id))
            {
                eprintln!("owo-mux failed to record agent profile for spawned session: {err}");
            }
            if let Some(target_folder_id) = folder_id {
                self.attach_spawned_session_to_folder(session_id, target_folder_id);
            }
        }
        self.finish_session_spawn(result, window, cx);
    }

    /// Persists a validated remote SSH Host into `config.toml` and hot-registers its live `tmux` backend so it appears immediately in the Sidebar Host carousel.
    pub(crate) fn add_remote_host(
        &mut self,
        config: RemoteHostConfig,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        config.validate().map_err(|err| err.to_string())?;
        if &config.id == self.runtime.local_host_id() {
            return Err(format!(
                "Host ID `{}` conflicts with the local Host.",
                config.id
            ));
        }
        if self
            .runtime
            .controller()
            .hosts()
            .iter()
            .any(|existing| existing.id == config.id)
        {
            return Err(format!("Host `{}` is already configured.", config.id));
        }
        let Some(config_path) = self.host_config_path.clone() else {
            return Err("Unable to resolve ~/.config/owo/mux.toml ($HOME unset).".into());
        };

        let echo_for_write = Arc::clone(&self.echo_suppressor);
        add_remote_host_to_config_path_with_hook(&config_path, &config, |digest| {
            if let Ok(mut sup) = echo_for_write.lock() {
                sup.record_local_hash(MUX_CONFIG_FILE_NAME, digest);
            }
        })
        .map_err(|err| err.to_string())?;

        let remote_backend = match RemoteTmuxSessionBackend::new_with_wakeup(
            config.clone(),
            self.pty_wakeup_signal.clone(),
        ) {
            Ok(backend) => backend,
            Err(err) => {
                self.rollback_remote_host_config(&config_path, &config.id);
                return Err(err.to_string());
            }
        };

        let host_id = config.id.clone();
        if let Err(err) = self.runtime.register_host(config.to_host()) {
            let mut backend = remote_backend;
            backend.begin_shutdown();
            spawn_on_qos_queue(ThreadQosClass::Background, move || {
                backend.finish_shutdown();
            })
            .detach();
            self.rollback_remote_host_config(&config_path, &host_id);
            return Err(err.to_string());
        }

        let host_label = config.label.clone();
        self.remote_host_configs.insert(host_id.clone(), config);
        self.pruned_remote_hosts.remove(&host_id);
        self.runtime
            .session_backend_mut()
            .add_remote_host(host_id, remote_backend);
        self.last_error = None;
        self.last_toasted_error = None;
        let _ = self.push_toast(
            ToastRequest::new(ToastKind::Info, format!("Added remote Host {host_label}")),
            cx,
        );
        self.pty_wakeup_signal.signal();
        self.reschedule_deadline_timer_if_sooner(cx);
        cx.notify();
        Ok(())
    }

    /// Removes a configured remote SSH Host from `mux.toml`, detaches its live Sessions and `tmux -C` worker without killing remote panes, and updates the UI immediately.
    pub(crate) fn remove_remote_host(
        &mut self,
        host_id: &HostId,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if host_id == self.runtime.local_host_id() {
            return Err(format!("Cannot remove the local Host `{host_id}`."));
        }
        let is_registered_remote = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .any(|host| &host.id == host_id && matches!(host.kind, HostKind::RemoteSsh { .. }));
        if !is_registered_remote {
            return Err(format!("Remote Host `{host_id}` is not registered."));
        }
        let Some(config_path) = self.host_config_path.clone() else {
            return Err("Unable to resolve ~/.config/owo/mux.toml ($HOME unset).".into());
        };

        let echo_for_remove = Arc::clone(&self.echo_suppressor);
        remove_remote_host_from_config_path_with_hook(&config_path, host_id, |digest| {
            if let Ok(mut sup) = echo_for_remove.lock() {
                sup.record_local_hash(MUX_CONFIG_FILE_NAME, digest);
            }
        })
        .map_err(|err| err.to_string())?;

        let detached_session_ids = self
            .runtime
            .unregister_remote_host(host_id)
            .map_err(|err| err.to_string())?;

        self.detach_remote_host_runtime(host_id, &detached_session_ids, cx);
        self.last_error = None;
        self.sync_active_session_repo(cx);
        self.sync_tickets_to_controller();
        self.persist_sessions_now();
        self.reschedule_deadline_timer(cx);
        cx.notify();
        Ok(())
    }

    /// Rolls back a failed remote-host `mux.toml` write while recording the restored digest in `echo_suppressor`.
    pub(super) fn rollback_remote_host_config(&self, config_path: &Path, host_id: &HostId) {
        let echo_for_rollback = Arc::clone(&self.echo_suppressor);
        if let Err(rollback_err) =
            remove_remote_host_from_config_path_with_hook(config_path, host_id, |digest| {
                if let Ok(mut sup) = echo_for_rollback.lock() {
                    sup.record_local_hash(MUX_CONFIG_FILE_NAME, digest);
                }
            })
        {
            eprintln!("owo-mux failed to roll back mux.toml for host `{host_id}`: {rollback_err}");
        }
    }

    /// Cleans up all in-memory UI, buddy, monitor, and backend state for an unregistered remote Host.
    pub(super) fn detach_remote_host_runtime(
        &mut self,
        host_id: &HostId,
        detached_session_ids: &[SessionId],
        cx: &mut Context<Self>,
    ) {
        self.remote_host_configs.remove(host_id);
        self.status_bar_usage_by_host
            .retain(|(cached_host, _), _| cached_host != host_id);
        self.last_system_metrics_by_host.remove(host_id);
        self.pruned_remote_hosts.remove(host_id);
        self.saved_remote_roster_hosts.remove(host_id);
        self.dismissed_remote_panes.remove(host_id);
        self.unadopted_remote_panes
            .retain(|pane| &pane.host_id != host_id);
        self.pending_remote_sessions
            .retain(|(_, persisted)| &persisted.host_id != host_id);
        self.tickets
            .dir_repo_cache
            .retain(|(cached_host, _), _| cached_host != host_id);
        self.remote_artifact_fetch.invalidate();

        if let Some(mut remote) = self
            .runtime
            .session_backend_mut()
            .remove_remote_host(host_id)
        {
            remote.begin_shutdown();
            spawn_on_qos_queue(ThreadQosClass::Background, move || {
                remote.finish_shutdown();
            })
            .detach();
        }

        for session_id in detached_session_ids {
            self.live_saved_session_slots.remove(session_id);
        }
        self.buddies
            .controller
            .prune_closed_sessions(self.runtime.controller().sessions());
        if !detached_session_ids.is_empty() {
            self.dismiss_transient_overlays(cx);
            self.center_terminal_pane.update(cx, |pane, _| {
                pane.selection.clear();
                pane.scroll.reset();
            });
        }

        let fallback_target = self
            .tickets
            .dispatch_launcher
            .as_ref()
            .filter(|launcher| &launcher.selected_host_id == host_id)
            .map(|launcher| (launcher.ticket.repository.clone(), launcher.launching));
        if let Some((repo_slug, was_launching)) = fallback_target
            && let Some(fallback_host) = self.runtime.controller().hosts().first().cloned()
        {
            if was_launching {
                self.tickets.dispatch_generation = self.tickets.dispatch_generation.wrapping_add(1);
            }
            let resolved_root = self
                .tickets
                .resolve_repo_root_for_host(&repo_slug, Some(&fallback_host.kind));
            if let Some(launcher) = self.tickets.dispatch_launcher.as_mut() {
                launcher.launching = false;
                launcher.selected_host_id = fallback_host.id;
                launcher.repo_root = resolved_root;
                launcher.error = None;
                launcher.recompute_preview(&self.tickets.config.agents);
            }
        }

        if let Some(monitor) = self.system_monitor.as_mut() {
            monitor.remove_host(host_id);
            if monitor.selected_host_id() == host_id {
                let local_host_id = self.runtime.local_host_id().clone();
                monitor.select_host(local_host_id.clone());
                if let Some(cached) = self.last_system_metrics_by_host.get(&local_host_id) {
                    monitor.apply_snapshot(cached.clone());
                }
                if self.is_system_monitor_actively_visible() {
                    self.restart_system_monitor_poll_task(cx);
                    let _ = self.push_built_in_webview_snapshot_if_active(true);
                }
            }
        }

        self.invalidate_pane_snapshot(TerminalPaneRole::Center, cx);
    }

    /// Cycles focus to the next Session with unread `NeedsAttention` status and syncs its repository.
    pub(crate) fn jump_next_attention_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_active = self.runtime.controller().active_session_id();
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        if let Some(target_id) = self.runtime.focus_next_attention_session() {
            if let Some(surface_target) = self
                .runtime
                .controller()
                .session(target_id)
                .and_then(|session| session.external_app.as_ref())
                .and_then(|ext| ext.surface.clone())
            {
                if let Err(err) = self.open_external_app_surface_target(
                    target_id,
                    surface_target,
                    Some(window),
                    cx,
                ) {
                    self.finish_session_focus_change(
                        previous_active != Some(target_id),
                        Some(window),
                        false,
                        cx,
                    );
                    self.set_last_error("cockpit.sessions", err.to_string());
                }
            } else {
                self.finish_session_focus_change(
                    previous_active != Some(target_id),
                    Some(window),
                    true,
                    cx,
                );
            }
            cx.notify();
        }
    }

    /// Routes a headless `--surface` external app focus to its `owo-ui://` webview session, or
    /// opens a local PTY pre-typed with `brew install OwO-Workshop/tap/owo` when `owo` is absent.
    pub(super) fn open_external_app_surface_target(
        &mut self,
        source_session_id: SessionId,
        target: OwOUiWebViewTarget,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<SessionId, CoreError> {
        if self.toasts.dismiss_for_session(source_session_id) {
            self.reschedule_deadline_timer(cx);
        }
        if !self.owo_cli_installed && !self.sim_mode {
            self.owo_cli_installed = resolve_owo_cli_binary().is_some();
        }
        match resolve_external_app_surface_focus_route(target, self.owo_cli_installed) {
            ExternalAppSurfaceFocusRoute::OpenWebView(webview_target) => self
                .open_ui_webview_session(webview_target, window, cx)
                .map(|(session_id, _)| session_id),
            ExternalAppSurfaceFocusRoute::PretypeBrewInstall(command) => {
                let host_id = self.runtime.local_host_id().clone();
                self.runtime.set_timestamp_ms(self.elapsed_ms());
                let install_session_id = self.runtime.spawn_session(
                    &host_id,
                    "Install OwO CLI".to_string(),
                    None,
                    Vec::new(),
                    None,
                )?;
                let input_result = self
                    .runtime
                    .send_raw_input(install_session_id, command.as_bytes());
                self.finish_session_focus_change(true, window, false, cx);
                self.notify_panels(
                    PanelDirtyMask::SIDEBAR
                        .union(PanelDirtyMask::TERMINAL)
                        .union(PanelDirtyMask::SHELL_CHROME),
                    cx,
                );
                input_result?;
                Ok(install_session_id)
            }
        }
    }

    /// Reconciles live remote SSH Hosts against a freshly reloaded `mux.toml` without dropping active local sessions.
    pub(super) fn reconcile_remote_hosts_from_config(
        &mut self,
        desired_remotes: Vec<RemoteHostConfig>,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut changed = false;
        let mut detached_any = false;
        let desired_ids: HashSet<HostId> = desired_remotes.iter().map(|r| r.id.clone()).collect();
        let existing_ids: Vec<HostId> = self.remote_host_configs.keys().cloned().collect();

        for old_id in existing_ids {
            if !desired_ids.contains(&old_id) {
                match self.runtime.unregister_remote_host(&old_id) {
                    Ok(detached_session_ids) => {
                        detached_any |= !detached_session_ids.is_empty();
                        self.detach_remote_host_runtime(&old_id, &detached_session_ids, cx);
                        changed = true;
                    }
                    Err(err) => {
                        eprintln!(
                            "owo-mux: config hot-reload failed to unregister host `{old_id}`: {err}"
                        );
                    }
                }
            }
        }

        for remote in desired_remotes {
            if &remote.id == self.runtime.local_host_id()
                || self.remote_host_configs.contains_key(&remote.id)
            {
                continue;
            }
            match RemoteTmuxSessionBackend::new_with_wakeup(
                remote.clone(),
                self.pty_wakeup_signal.clone(),
            ) {
                Ok(mut backend) => {
                    if let Err(err) = self.runtime.register_host(remote.to_host()) {
                        eprintln!(
                            "owo-mux: config hot-reload failed to register host `{}`: {err}",
                            remote.id
                        );
                        backend.begin_shutdown();
                        spawn_on_qos_queue(ThreadQosClass::Background, move || {
                            backend.finish_shutdown();
                        })
                        .detach();
                        continue;
                    }
                    let host_id = remote.id.clone();
                    self.remote_host_configs.insert(host_id.clone(), remote);
                    self.runtime
                        .session_backend_mut()
                        .add_remote_host(host_id, backend);
                    changed = true;
                }
                Err(err) => {
                    eprintln!(
                        "owo-mux: config hot-reload failed to start backend for host `{}`: {err}",
                        remote.id
                    );
                }
            }
        }

        if changed {
            self.sync_active_session_repo(cx);
            self.sync_tickets_to_controller();
            self.persist_sessions_now();
            let mask = if detached_any {
                PanelDirtyMask::SIDEBAR
                    .union(PanelDirtyMask::TERMINAL)
                    .union(PanelDirtyMask::AMBIENT)
                    .union(PanelDirtyMask::STATUS_BAR)
            } else {
                PanelDirtyMask::SIDEBAR
            };
            self.notify_panels(mask, cx);
            self.reschedule_deadline_timer(cx);
            cx.notify();
        }
        changed
    }

    /// Reloads declarative `[mux.apps.<id>]` launchers from `~/.config/owo/mux.toml` without touching sim state.
    pub(super) fn reload_configured_apps(&mut self, cx: &mut Context<Self>) {
        if self.sim_mode {
            return;
        }
        match load_default_configured_mux_apps() {
            Ok(apps) => {
                if apps != self.configured_apps {
                    self.configured_apps = apps;
                    self.notify_panels(PanelDirtyMask::SIDEBAR, cx);
                }
            }
            Err(err) => {
                self.set_last_error("cockpit.sessions", err.to_string());
            }
        }
    }

    /// Launches or focuses a validated `[mux.apps.<id>]` external app via explicit argv (zero shell),
    /// upserting and focusing its External App Session and notifying `watch-stage` subscribers.
    pub(crate) fn launch_or_focus_configured_app(
        &mut self,
        app_id: &str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<(SessionId, bool, bool), ControlError> {
        let Some(app) = self
            .configured_apps
            .iter()
            .find(|candidate| candidate.id == app_id)
            .cloned()
        else {
            return Err(ControlError::ExecutionFailed(format!(
                "configured app `{app_id}` does not exist"
            )));
        };

        let home_dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .or_else(|| self.sim_mode.then(|| PathBuf::from("/Users/sim")));
        let (program, args) =
            resolve_launch_invocation(&app, home_dir.as_deref()).map_err(|err| {
                ControlError::InvalidParams {
                    tool: "launch_configured_app".into(),
                    message: err.to_string(),
                }
            })?;

        if let Some(existing_id) =
            find_matching_session_for_configured_app(self.runtime.controller().sessions(), &app)
        {
            let reusable = self
                .runtime
                .controller()
                .session(existing_id)
                .is_some_and(|session| {
                    if session.status == SessionStatus::Stopped {
                        return false;
                    }
                    match session.external_app.as_ref().and_then(|ext| ext.pid) {
                        Some(pid) => self.sim_mode || macos_window::is_process_alive(pid),
                        None => true,
                    }
                });
            if reusable {
                self.dismiss_transient_overlays(cx);
                self.center_webview.show_terminal();
                let previous_active = self.runtime.controller().active_session_id();
                self.runtime.set_timestamp_ms(self.elapsed_ms());
                self.runtime.focus_session(existing_id)?;
                self.finish_session_focus_change(
                    previous_active != Some(existing_id),
                    window,
                    true,
                    cx,
                );
                self.notify_panels(
                    PanelDirtyMask::SIDEBAR
                        .union(PanelDirtyMask::TERMINAL)
                        .union(PanelDirtyMask::SHELL_CHROME),
                    cx,
                );
                return Ok((existing_id, false, app.dock));
            }
        }

        let spawned_pid = if self.sim_mode {
            None
        } else {
            let is_open_wrapper = program == Path::new("/usr/bin/open");
            let mut child = Command::new(&program)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|err| {
                    ControlError::ExecutionFailed(format!(
                        "failed to launch configured app `{}`: {err}",
                        app.id
                    ))
                })?;
            let child_pid = (!is_open_wrapper)
                .then(|| child.id())
                .filter(|&pid| pid > 0);
            let _ = std::thread::Builder::new()
                .name(format!("owo-app-reap-{}", app.id))
                .spawn(move || {
                    let _ = child.wait();
                });
            child_pid
        };

        let target =
            app.to_external_app_target(spawned_pid)
                .map_err(|err| ControlError::InvalidParams {
                    tool: "launch_configured_app".into(),
                    message: err.to_string(),
                })?;
        let session_id = self.runtime.register_external_app_session(
            app.title.clone(),
            target,
            app.folder.as_deref(),
        )?;
        let _ =
            self.runtime
                .set_session_status_with_subtitle(session_id, SessionStatus::Running, None);

        self.dismiss_transient_overlays(cx);
        self.center_webview.show_terminal();
        let previous_active = self.runtime.controller().active_session_id();
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        self.runtime.focus_session(session_id)?;
        self.finish_session_focus_change(previous_active != Some(session_id), window, false, cx);
        self.reschedule_deadline_timer(cx);
        self.notify_panels(
            PanelDirtyMask::SIDEBAR
                .union(PanelDirtyMask::TERMINAL)
                .union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
        Ok((session_id, true, app.dock))
    }

    /// Idempotently launches a declarative workspace preset from `~/.config/owo/workspaces/<slug>.toml`.
    ///
    /// Expands `include` recursively, creates any missing Sidebar folders, spawns any missing
    /// sessions with their configured host/cwd/agent, assigns folders, and persists `sessions.json`.
    pub(super) fn launch_workspace_preset(
        &mut self,
        slug: &str,
        cx: &mut Context<Self>,
    ) -> Result<(Vec<String>, Vec<SessionId>, usize), ControlError> {
        let Some(dir) = default_workspace_presets_dir() else {
            return Err(ControlError::ExecutionFailed(
                "cannot resolve ~/.config/owo/workspaces directory".into(),
            ));
        };
        let resolved = resolve_workspace_preset_sessions(&dir, slug)
            .map_err(|err| ControlError::ExecutionFailed(err.to_string()))?;
        let plan = plan_preset_launch(
            self.runtime.controller().folders(),
            self.runtime.controller().sessions(),
            &resolved,
        );
        validate_preset_launch_hosts(
            slug,
            self.runtime.controller().hosts(),
            &plan.sessions_to_spawn,
        )?;

        let mut folder_id_by_name: HashMap<String, String> = self
            .runtime
            .controller()
            .folders()
            .iter()
            .map(|folder| (folder.name.clone(), folder.id.clone()))
            .collect();
        let mut created_folders = Vec::new();
        for folder_name in &plan.folders_to_create {
            let folder = self.runtime.create_folder(folder_name)?;
            folder_id_by_name.insert(folder.name.clone(), folder.id.clone());
            created_folders.push(folder.name);
        }

        let login_shell = LocalPtySessionBackend::default_login_shell();
        let mut created_sessions = Vec::new();
        for spec in &plan.sessions_to_spawn {
            let target_host_id = HostId::new(spec.host.clone());
            let target_host = self
                .runtime
                .controller()
                .hosts()
                .iter()
                .find(|host| host.id == target_host_id)
                .cloned()
                .ok_or_else(|| {
                    ControlError::ExecutionFailed(format!(
                        "workspace preset `{slug}` references unknown host `{target_host_id}`"
                    ))
                })?;

            let (program, args, canonical_agent_profile) =
                if let Some(agent_id) = spec.agent.as_deref() {
                    if let Some((canonical_id, spawn_cmd)) = resolve_agent_profile_spawn_command(
                        &self.tickets.config.agents,
                        agent_id,
                        self.app_settings.dangerously_skip_permissions,
                        spec.cwd.clone(),
                        &target_host,
                        &login_shell,
                    ) {
                        (spawn_cmd.program, spawn_cmd.args, Some(canonical_id))
                    } else {
                        let cmd = self.tickets.config.agents.resolve_command(agent_id);
                        let spawn_cmd = build_agent_spawn_command(
                            &cmd,
                            &[],
                            spec.cwd.clone(),
                            &target_host,
                            &login_shell,
                        );
                        (
                            spawn_cmd.program,
                            spawn_cmd.args,
                            Some(agent_id.to_string()),
                        )
                    }
                } else {
                    (None, Vec::new(), None)
                };

            let session_id = self.runtime.spawn_session(
                &target_host_id,
                spec.title.clone(),
                program,
                args,
                spec.cwd.clone(),
            )?;
            if !spec.title.trim().is_empty() {
                self.runtime.set_session_user_named(session_id, true)?;
            }
            if &target_host_id != self.runtime.local_host_id() {
                self.saved_remote_roster_hosts.insert(target_host_id);
            }
            if let Some(next_number) = self.next_session_label_number.checked_add(1) {
                self.next_session_label_number = next_number;
            }
            if let Some(profile_id) = canonical_agent_profile
                && let Err(err) = self
                    .runtime
                    .set_session_agent_profile(session_id, Some(profile_id))
            {
                eprintln!("owo-mux failed to record preset agent profile: {err}");
            }
            if let Some(folder_name) = spec.folder.as_deref()
                && let Some(folder_id) = folder_id_by_name.get(folder_name)
            {
                self.runtime
                    .set_session_folder(session_id, Some(folder_id))?;
            }
            created_sessions.push(session_id);
        }

        if !created_folders.is_empty() || !created_sessions.is_empty() {
            self.last_error = None;
            self.mark_pane_snapshot_dirty(TerminalPaneRole::Center, cx);
            self.persist_sessions_now();
            self.sync_terminal_bridge(self.elapsed_ms());
            self.notify_panels(
                PanelDirtyMask::SIDEBAR
                    .union(PanelDirtyMask::TERMINAL)
                    .union(PanelDirtyMask::SHELL_CHROME),
                cx,
            );
        }

        Ok((created_folders, created_sessions, plan.skipped_sessions))
    }

    /// Snapshots currently open non-helper/non-webview Sessions and Sidebar folders to `~/.config/owo/workspaces/<slug>.toml`.
    pub(super) fn save_current_workspace_preset(
        &self,
        slug: &str,
        label: Option<&str>,
    ) -> Result<(WorkspacePreset, PathBuf), ControlError> {
        let Some(dir) = default_workspace_presets_dir() else {
            return Err(ControlError::ExecutionFailed(
                "cannot resolve ~/.config/owo/workspaces directory".into(),
            ));
        };
        let preset = snapshot_workspace_preset(
            slug,
            label.unwrap_or(slug),
            self.runtime.controller().folders(),
            self.runtime.controller().sessions(),
        )
        .map_err(|err| ControlError::ExecutionFailed(err.to_string()))?;
        let path = save_workspace_preset(&dir, slug, &preset)
            .map_err(|err| ControlError::ExecutionFailed(err.to_string()))?;
        Ok((preset, path))
    }

    /// Switches focus to the previous or next Session and synchronizes snapshot, repo, and focus state.
    pub(super) fn switch_session_by_direction(
        &mut self,
        direction: SessionSwitchDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_active = self.runtime.controller().active_session_id();
        self.runtime.set_timestamp_ms(self.elapsed_ms());
        if let Some(target_id) = apply_session_switch_direction(&mut self.runtime, direction) {
            self.finish_session_focus_change(
                previous_active != Some(target_id),
                Some(window),
                true,
                cx,
            );
            cx.notify();
        }
    }

    /// Builds a lookup of currently open live Sessions keyed by `(host_id, tmux_pane_id)` (`RULE-027`).
    pub(super) fn live_sessions_by_tmux_pane(&self) -> HashMap<(HostId, String), SessionId> {
        let backend = self.runtime.session_backend();
        let mut live = HashMap::new();
        for session in self.runtime.controller().sessions() {
            if let Some(pane_id) = backend.session_tmux_pane_id(session.id) {
                live.entry((session.host_id.clone(), pane_id))
                    .or_insert(session.id);
            }
        }
        live
    }

    /// Projects any live unattached `tmux` panes into the pure `&[UnattachedPaneItem]` seam consumed
    /// by both the Session Tracker modal and `Cmd+K` Command Palette (`RULE-027`), excluding panes
    /// already present in `live_sessions`.
    pub(super) fn unattached_live_panes_excluding(
        &self,
        live_sessions: &HashMap<(HostId, String), SessionId>,
    ) -> Vec<UnattachedPaneItem> {
        self.unadopted_remote_panes
            .iter()
            .filter(|discovered| {
                !live_sessions
                    .contains_key(&(discovered.host_id.clone(), discovered.pane.pane_id.clone()))
            })
            .map(|discovered| UnattachedPaneItem {
                host_id: discovered.host_id.clone(),
                tmux_pane_id: discovered.pane.pane_id.clone(),
                tmux_window_id: discovered.pane.window_id.clone(),
                title: discovered.display_title(),
                working_directory: discovered.pane.working_directory.clone(),
                current_command: discovered.pane.current_command.clone(),
            })
            .collect()
    }

    /// Shared state transition opening or focusing the built-in `owo-mux://session-tracker` WebView Session (`RULE-027`).
    pub(super) fn open_session_tracker_inner(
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
        self.open_built_in_webview_session(MuxBuiltInSurface::SessionTracker, window, cx)?;
        self.sync_modal_webview_occlusion();
        let _ = self.push_built_in_webview_snapshot_if_active(true);
        self.reschedule_deadline_timer(cx);
        Ok(())
    }

    /// Shared state transition closing any open `owo-mux://session-tracker` built-in WebView Session (`RULE-027`).
    pub(super) fn close_session_tracker_inner(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<(), CoreError> {
        for id in built_in_surface_session_ids(
            self.runtime.controller(),
            MuxBuiltInSurface::SessionTracker,
        ) {
            self.close_session_inner(id, None, false, cx)?;
        }
        self.sync_modal_webview_occlusion();
        self.reschedule_deadline_timer(cx);
        Ok(())
    }

    /// Toggles the built-in `owo-mux://session-tracker` WebView Session open/focused or closed.
    pub(crate) fn toggle_session_tracker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if is_built_in_surface_active(self.runtime.controller(), MuxBuiltInSurface::SessionTracker)
        {
            if let Err(err) = self.close_session_tracker_inner(cx) {
                self.set_last_error("cockpit.sessions", err.to_string());
            }
            self.focus_center_terminal(window, cx);
            cx.notify();
        } else {
            self.open_session_tracker(window, cx);
        }
    }

    /// Returns the Unix epoch millisecond clock used by Session Tracker relative closed-age labels (`RULE-027`).
    pub(super) fn session_tracker_epoch_ms(&self) -> u64 {
        #[cfg(any(test, feature = "sim-harness"))]
        if self.sim_mode {
            return self.sim_epoch_ms;
        }
        current_epoch_ms()
    }

    /// Opens or focuses the built-in `owo-mux://session-tracker` WebView Session.
    pub(crate) fn open_session_tracker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = self.open_session_tracker_inner(Some(window), cx) {
            self.set_last_error("cockpit.sessions", err.to_string());
        }
        cx.notify();
    }

    /// Removes one closed Session entry from `session-history.json` and refreshes any active Session Tracker WebView Session.
    pub(super) fn delete_session_history_entry(
        &mut self,
        entry: SessionHistoryEntry,
        cx: &mut Context<Self>,
    ) {
        if self.session_history.remove_entry(&entry) {
            self.persist_session_history_now();
            self.refresh_open_session_tracker();
            cx.notify();
        }
    }

    /// Clears all closed Session history entries from `session-history.json` and refreshes any active Session Tracker WebView Session.
    pub(super) fn clear_session_history(&mut self, cx: &mut Context<Self>) {
        if self.session_history.clear() {
            self.persist_session_history_now();
            self.refresh_open_session_tracker();
            cx.notify();
        }
    }

    /// Closes all active user Sessions (excluding `is_helper` and `SessionTracker`),
    /// clears `pending_remote_sessions`, persists `sessions.json`, and refreshes any open Session Tracker.
    pub(super) fn clear_all_sessions(&mut self, cx: &mut Context<Self>) {
        let user_session_ids = clearable_user_session_ids(self.runtime.controller());
        if let Some(err) = close_session_batch(user_session_ids, |id| {
            self.close_session_inner(id, None, false, cx)
        }) {
            self.set_last_error("cockpit.sessions", err);
        }
        if !self.pending_remote_sessions.is_empty() {
            self.pending_remote_sessions.clear();
        }
        self.persist_sessions_now();
        self.refresh_open_session_tracker();
        cx.notify();
    }

    /// Pushes a fresh snapshot into the active `owo-mux://session-tracker` WebView Session, if open.
    pub(super) fn refresh_open_session_tracker(&mut self) {
        if is_built_in_surface_active(self.runtime.controller(), MuxBuiltInSurface::SessionTracker)
        {
            let _ = self.push_built_in_webview_snapshot_if_active(true);
        }
    }

    /// Returns an already-open live Session bound to `(host_id, tmux_pane_id)`, if any, so attach/reopen never spawns duplicates.
    pub(super) fn find_live_session_for_tmux_pane(
        &self,
        host_id: &HostId,
        tmux_pane_id: &str,
    ) -> Option<SessionId> {
        let backend = self.runtime.session_backend();
        self.runtime
            .controller()
            .sessions()
            .iter()
            .find(|session| {
                &session.host_id == host_id
                    && backend.session_tmux_pane_id(session.id).as_deref() == Some(tmux_pane_id)
            })
            .map(|session| session.id)
    }

    /// Restores Buddy and unlinked Ticket metadata from a closed history entry onto `session_id` without
    /// stealing a Ticket link currently owned by another live Session (`RULE-027`).
    pub(super) fn restore_history_entry_metadata(
        &mut self,
        session_id: SessionId,
        entry: &SessionHistoryEntry,
    ) {
        let mut persisted = entry.to_persisted_session();
        if let Some(ticket_id) = persisted.linked_ticket_id.as_ref()
            && self
                .runtime
                .controller()
                .linked_sessions_by_ticket()
                .contains_key(ticket_id)
        {
            persisted.linked_ticket_id = None;
        }
        let linked_ticket = persisted.linked_ticket_id.is_some();
        if let Err(err) = apply_restored_session_metadata(
            &mut self.runtime,
            &mut self.buddies.controller,
            session_id,
            &persisted,
        ) {
            eprintln!("owo-mux failed to restore history metadata for session {session_id}: {err}");
        }
        if linked_ticket {
            self.sync_tickets_to_controller();
        }
    }

    /// Re-attaches a live unattached `tmux` pane into the Sidebar without spawning a duplicate,
    /// restoring title, Buddy, and linked Ticket metadata from any matching history entry.
    pub(super) fn attach_unattached_pane(
        &mut self,
        pane: UnattachedPaneItem,
        restored_metadata: Option<&SessionHistoryEntry>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if let Some(existing_id) =
            self.find_live_session_for_tmux_pane(&pane.host_id, &pane.tmux_pane_id)
        {
            if let Some(window) = window {
                self.focus_session_by_id(existing_id, window, cx);
            } else {
                self.focus_session_from_built_in_webview(existing_id, cx);
            }
            return;
        }

        let effective_metadata = restored_metadata.cloned().or_else(|| {
            self.session_history
                .find_by_tmux_pane(&pane.host_id, &pane.tmux_pane_id)
                .cloned()
        });
        let title = effective_metadata
            .as_ref()
            .map(|entry| entry.title.clone())
            .unwrap_or_else(|| pane.title.clone());
        let discovered = DiscoveredRemotePane {
            host_id: pane.host_id.clone(),
            pane: TmuxPaneInfo {
                session_id: String::new(),
                session_name: String::new(),
                window_id: pane.tmux_window_id.clone(),
                window_name: pane.title.clone(),
                pane_id: pane.tmux_pane_id.clone(),
                working_directory: pane.working_directory.clone(),
                is_dead: false,
                dead_status: None,
                dead_signal: None,
                pane_pid: None,
                current_command: pane.current_command.clone(),
                pane_title: None,
            },
        };

        let adopted = self.runtime.adopt_session(
            &discovered.host_id,
            title,
            discovered.pane.working_directory.clone(),
        );
        match adopted {
            Ok(session_id) => {
                let viewport = self.runtime.viewport_size();
                if let Err(err) =
                    self.runtime
                        .session_backend_mut()
                        .adopt_pane(session_id, &discovered, viewport)
                {
                    if let Err(close_err) = self.runtime.close_session(session_id) {
                        eprintln!(
                            "owo-mux failed to roll back unattached pane {session_id}: {close_err}"
                        );
                    }
                    self.finish_session_spawn_with_optional_window(Err(err), window, cx);
                    return;
                }
                self.unadopted_remote_panes.retain(|entry| {
                    !(entry.host_id == pane.host_id && entry.pane.pane_id == pane.tmux_pane_id)
                });
                clear_dismissed_remote_pane(
                    &mut self.dismissed_remote_panes,
                    &pane.host_id,
                    &pane.tmux_pane_id,
                );
                self.startup_fallback_shell_pending = false;
                if let Some(entry) = effective_metadata.as_ref() {
                    self.restore_history_entry_metadata(session_id, entry);
                }
                if let Err(err) = self.runtime.focus_session(session_id) {
                    eprintln!("owo-mux failed to focus newly attached session {session_id}: {err}");
                }
                self.finish_session_spawn_with_optional_window(Ok(session_id), window, cx);
            }
            Err(err) => self.finish_session_spawn_with_optional_window(Err(err), window, cx),
        }
    }

    /// Reopens a closed Session from `session-history.json`, focusing an already-open live Session or
    /// re-attaching a matching live unattached `tmux` pane before spawning a fresh Session.
    pub(super) fn reopen_session_from_history(
        &mut self,
        entry: SessionHistoryEntry,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let live_sessions = self.live_sessions_by_tmux_pane();
        let unattached = self.unattached_live_panes_excluding(&live_sessions);
        let entry = match resolve_session_tracker_action(
            &SessionTrackerItem::PreviousSession(entry),
            &live_sessions,
            &unattached,
        ) {
            SessionTrackerAction::FocusLiveSession(existing_id) => {
                if let Some(window) = window {
                    self.focus_session_by_id(existing_id, window, cx);
                } else {
                    self.focus_session_from_built_in_webview(existing_id, cx);
                }
                return;
            }
            SessionTrackerAction::AttachUnattachedPane {
                pane,
                restored_metadata,
            } => {
                self.attach_unattached_pane(pane, restored_metadata.as_ref(), window, cx);
                return;
            }
            SessionTrackerAction::ReopenClosedSession(entry) => entry,
        };

        let host_registered = self
            .runtime
            .controller()
            .hosts()
            .iter()
            .any(|host| host.id == entry.host_id);
        if !host_registered {
            self.set_last_error("cockpit.sessions", format!(
                "Cannot reopen `{}`: Host `{}` is not configured",
                entry.title, entry.host_id
            ));
            cx.notify();
            return;
        }

        let working_directory = if entry.host_id == *self.runtime.local_host_id() {
            let home_dir = std::env::var("HOME")
                .ok()
                .filter(|home| !home.trim().is_empty());
            resolve_restored_working_directory(
                entry.working_directory.as_deref(),
                home_dir.as_deref(),
                Path::is_dir,
            )
        } else {
            entry.working_directory.clone()
        };

        let result = self.runtime.spawn_session(
            &entry.host_id,
            entry.title.clone(),
            None,
            Vec::new(),
            working_directory,
        );
        if let Ok(session_id) = result {
            self.restore_history_entry_metadata(session_id, &entry);
        }
        self.finish_session_spawn_with_optional_window(result, window, cx);
    }
}

/// Validates that every host referenced by `sessions_to_spawn` exists in `known_hosts` before creating folders or sessions.
fn validate_preset_launch_hosts(
    slug: &str,
    known_hosts: &[Host],
    sessions_to_spawn: &[owo_mux_core::WorkspacePresetSession],
) -> Result<(), ControlError> {
    for spec in sessions_to_spawn {
        let target_host_id = HostId::new(spec.host.clone());
        if !known_hosts.iter().any(|host| host.id == target_host_id) {
            return Err(ControlError::ExecutionFailed(format!(
                "workspace preset `{slug}` references unknown host `{target_host_id}`"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod recording_indicator_tests {
    use super::*;
    use owo_mux_core::{SessionIndicator, WorkspacePresetSession};

    #[test]
    fn validate_preset_launch_hosts_rejects_unknown_hosts_before_mutation() {
        let hosts = vec![
            Host::local(HostId::new("local"), "Local"),
            Host::remote_ssh(HostId::new("buildbox"), "Build Box", "buildbox"),
        ];
        let valid_specs = vec![
            WorkspacePresetSession {
                title: "Local Shell".into(),
                host: "local".into(),
                cwd: None,
                agent: None,
                folder: Some("Core".into()),
            },
            WorkspacePresetSession {
                title: "Remote Build".into(),
                host: "buildbox".into(),
                cwd: Some("/Volumes/Data/src".into()),
                agent: Some("claude".into()),
                folder: Some("Core".into()),
            },
        ];
        assert!(validate_preset_launch_hosts("master-workspace", &hosts, &valid_specs).is_ok());

        let invalid_specs = vec![
            valid_specs[0].clone(),
            WorkspacePresetSession {
                title: "Missing Host".into(),
                host: "unknown-box".into(),
                cwd: None,
                agent: None,
                folder: Some("Remote".into()),
            },
        ];
        let result = validate_preset_launch_hosts("master-workspace", &hosts, &invalid_specs);
        assert!(matches!(
            result,
            Err(ControlError::ExecutionFailed(ref message))
                if message.contains(
                    "workspace preset `master-workspace` references unknown host `unknown-box`"
                )
        ));
    }

    #[test]
    fn recording_indicator_gates_sidebar_breathing_timer_to_20hz_and_returns_to_0hz_idle()
    -> Result<(), CoreError> {
        let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let s1 = controller.create_session(&HostId::new("local"), "main".into(), None)?;

        assert!(!controller_any_session_recording(&controller));
        assert_eq!(
            sidebar_breathing_next_deadline_ms(
                1_000,
                false,
                controller_any_session_needs_attention(&controller)
                    || controller_any_session_recording(&controller)
            ),
            None
        );

        controller.set_session_indicator(s1, SessionIndicator::Recording)?;
        assert!(controller_any_session_recording(&controller));
        assert_eq!(
            sidebar_breathing_next_deadline_ms(
                1_000,
                false,
                controller_any_session_needs_attention(&controller)
                    || controller_any_session_recording(&controller)
            ),
            Some(1_000 + crate::theme::BREATHING_FRAME_INTERVAL_MS)
        );

        controller.set_session_indicator(s1, SessionIndicator::None)?;
        assert!(!controller_any_session_recording(&controller));
        assert_eq!(
            sidebar_breathing_next_deadline_ms(
                1_050,
                false,
                controller_any_session_needs_attention(&controller)
                    || controller_any_session_recording(&controller)
            ),
            None
        );
        Ok(())
    }
}
