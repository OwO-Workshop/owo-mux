use super::*;

/// Removes and returns the persisted `(saved_slot, metadata)` entry matching `(host_id, tmux_pane_id)`, if present.
pub(super) fn take_matching_indexed_persisted_remote(
    pending_remote: &mut Vec<(usize, PersistedSession)>,
    host_id: &HostId,
    tmux_pane_id: &str,
) -> Option<(usize, PersistedSession)> {
    let position = pending_remote.iter().position(|(_, entry)| {
        &entry.host_id == host_id && entry.tmux_pane_id.as_deref() == Some(tmux_pane_id)
    })?;
    Some(pending_remote.remove(position))
}

/// Consumes the first pre-#56 legacy local persisted entry (`tmux_pane_id: None`) so upgrading to local `tmux` preserves saved tab metadata and slot order.
pub(super) fn take_first_legacy_local_persisted(
    pending_persisted: &mut Vec<(usize, PersistedSession)>,
    local_host_id: &HostId,
) -> Option<(usize, PersistedSession)> {
    let position = pending_persisted
        .iter()
        .position(|(_, entry)| &entry.host_id == local_host_id && entry.tmux_pane_id.is_none())?;
    Some(pending_persisted.remove(position))
}

/// Orders discovered `tmux` panes to match their saved `sessions.json` slot indices, keeping unmatched panes stably afterward.
pub(super) fn sort_discovered_panes_by_persisted_order(
    discovered: &mut [DiscoveredRemotePane],
    pending_persisted: &[(usize, PersistedSession)],
) {
    discovered.sort_by_key(|pane| {
        pending_persisted
            .iter()
            .find(|(_, saved)| {
                saved.host_id == pane.host_id
                    && saved.tmux_pane_id.as_deref() == Some(pane.pane.pane_id.as_str())
            })
            .map_or(usize::MAX, |(saved_slot, _)| *saved_slot)
    });
}

/// Resolves the Sidebar title for an adopted `tmux` pane, honoring persisted titles and clean local window names.
#[cfg(test)]
pub(super) fn resolve_adopted_pane_title(
    pane: &DiscoveredRemotePane,
    local_host_id: &HostId,
    matched_persisted: Option<&PersistedSession>,
) -> String {
    resolve_adopted_pane_title_and_pin(pane, local_host_id, matched_persisted).0
}

/// Resolves `(title, should_pin_user_named)` for an adopted `tmux` pane, preserving persisted
/// titles verbatim, pinning custom `window_name` values, and falling back to working-directory
/// basename when `window_name` is generic.
pub(super) fn resolve_adopted_pane_title_and_pin(
    pane: &DiscoveredRemotePane,
    local_host_id: &HostId,
    matched_persisted: Option<&PersistedSession>,
) -> (String, bool) {
    if let Some(saved) = matched_persisted {
        return (saved.title.clone(), saved.user_named);
    }
    unpersisted_adopted_pane_title_and_pin(pane, local_host_id)
}

pub(super) fn unpersisted_adopted_pane_title_and_pin(
    pane: &DiscoveredRemotePane,
    local_host_id: &HostId,
) -> (String, bool) {
    let is_local = &pane.host_id == local_host_id;
    let window_name = pane.pane.window_name.trim();
    if !window_name.is_empty() && !is_generic_shell_title(window_name) {
        let title = if is_local {
            window_name.to_string()
        } else {
            pane.display_title()
        };
        return (title, true);
    }
    if let Some(dir_title) = pane
        .pane
        .working_directory
        .as_deref()
        .and_then(auto_session_title_from_working_directory)
    {
        return (dir_title, false);
    }
    let fallback = if is_local {
        if !window_name.is_empty() {
            window_name.to_string()
        } else {
            default_shell_label()
        }
    } else {
        pane.display_title()
    };
    (fallback, false)
}

/// Returns `true` once every configured persistent `tmux` Host has completed initial `list-panes` pane adoption.
pub(super) fn are_all_tmux_hosts_synced(
    configured_tmux_hosts: &[HostId],
    adopted_synced_hosts: &HashSet<HostId>,
) -> bool {
    configured_tmux_hosts
        .iter()
        .all(|host_id| adopted_synced_hosts.contains(host_id))
}

/// Loads persisted closed-session history on startup, falling back to an empty `SessionHistory` on missing or corrupt files
/// and disabling overwrite when an `UnsupportedVersion` file is encountered so downgrades never clobber newer data.
pub(super) fn restore_startup_session_history(
    session_history_path: Option<&Path>,
) -> (SessionHistory, bool) {
    let Some(path) = session_history_path else {
        return (SessionHistory::new(), true);
    };
    match load_session_history(path) {
        Ok(Some(history)) => (history, true),
        Ok(None) => (SessionHistory::new(), true),
        Err(err @ SessionHistoryError::UnsupportedVersion(_)) => {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Error,
                "startup",
                None,
                None,
                &format!(
                    "owo-mux refusing to overwrite newer session history ({}): {err}",
                    path.display()
                ),
            );
            (SessionHistory::new(), false)
        }
        Err(err) => {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Error,
                "startup",
                None,
                None,
                &format!(
                    "owo-mux failed to load session history ({}): {err}; starting with empty history",
                    path.display()
                ),
            );
            (SessionHistory::new(), true)
        }
    }
}

/// Startup Session restoration outcome returned by `restore_startup_sessions`.
pub(super) struct RestoredStartupSessions {
    /// Persisted local/remote `tmux` metadata paired with original `sessions.json` slot indices waiting for adoption.
    pub(super) pending_remote_sessions: Vec<(usize, PersistedSession)>,
    /// Original `sessions.json` slot indices for synchronously restored live local Sessions.
    pub(super) live_saved_session_slots: HashMap<SessionId, usize>,
    /// Next numeric suffix counter for newly spawned default Session labels.
    pub(super) next_session_label_number: u64,
    /// Restored Left Sessions Sidebar display mode (`Expanded` or `Condensed`).
    pub(super) sidebar_mode: SidebarMode,
    /// Per-Host sets of remote `tmux` pane IDs explicitly dismissed by the user.
    pub(super) dismissed_remote_panes: BTreeMap<HostId, BTreeSet<String>>,
    /// Remote Hosts that already have a saved session roster or dismissed panes in `sessions.json`.
    pub(super) saved_remote_roster_hosts: HashSet<HostId>,
    /// `true` when startup deferred spawning a fallback local shell until configured `tmux` Hosts settle.
    pub(super) startup_fallback_shell_pending: bool,
    /// Restored `(session_id, custom_buddy_id)` pairs applied after `restore_startup_sessions`.
    pub(super) restored_custom_buddies: Vec<(SessionId, String)>,
}

/// Determines whether local persistent `tmux` should eagerly bootstrap an empty `owo-mux-local`
/// session when no local session is already running.
///
/// Returns `false` when `sessions.json` has zero saved local Sessions and either saved remote Sessions
/// or adopting remote Hosts are configured, preventing a spurious local `zsh` pane on restart.
pub(super) fn should_bootstrap_local_tmux_session(
    loaded_sessions_state: Option<&PersistedSessionsState>,
    local_host_id: &HostId,
    registered_remote_hosts: &HashSet<HostId>,
    has_adopting_remote_hosts: bool,
) -> bool {
    let has_saved_local = loaded_sessions_state.is_some_and(|state| {
        state
            .sessions
            .iter()
            .any(|entry| &entry.host_id == local_host_id)
    });
    if has_saved_local {
        return true;
    }
    let has_saved_remote = loaded_sessions_state.is_some_and(|state| {
        state.sessions.iter().any(|entry| {
            &entry.host_id != local_host_id
                && entry.tmux_pane_id.is_some()
                && registered_remote_hosts.contains(&entry.host_id)
        })
    });
    !has_saved_remote && !has_adopting_remote_hosts
}

/// Advances `next_label_number` so it always stays strictly above `session_count` (`RULE-027`).
pub(super) fn bump_next_session_label_number(next_label_number: &mut u64, session_count: usize) {
    let next_after = u64::try_from(session_count)
        .ok()
        .and_then(|count| count.checked_add(1))
        .unwrap_or(*next_label_number);
    *next_label_number = (*next_label_number).max(next_after);
}

/// Loads `sessions.json` once at startup, logging read/parse errors instead of silently swallowing them (`RULE-025`).
pub(super) fn load_startup_sessions_state(
    sessions_state_path: Option<&Path>,
) -> Option<PersistedSessionsState> {
    match sessions_state_path {
        Some(path) => match load_sessions_state(path) {
            Ok(state) => state,
            Err(err) => {
                owo_mux_core::log_event(
                    owo_mux_core::LogLevel::Error,
                    "startup",
                    None,
                    None,
                    &format!(
                        "owo-mux failed to load persisted sessions ({}): {err}; starting default session",
                        path.display()
                    ),
                );
                None
            }
        },
        None => {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Warn,
                "startup",
                None,
                None,
                "owo-mux HOME environment variable unset; session persistence disabled",
            );
            None
        }
    }
}

/// Borrowed startup configuration inputs passed to `restore_startup_sessions`.
pub(super) struct StartupRestoreOptions<'a> {
    /// User `$HOME` directory used to validate and fall back persisted working directories.
    pub(super) home_dir: Option<&'a str>,
    /// Preferred Sidebar display mode from `settings.json` when no `sessions.json` exists yet.
    pub(super) default_sidebar_mode: SidebarMode,
    /// Validated `[agents.*]` registry used to restore local Sessions launched from agent profiles.
    pub(super) agents: &'a AgentRegistry,
    /// Whether opt-in `skip_permissions_flag` is prepended when restoring configured agent profiles.
    pub(super) dangerously_skip_permissions: bool,
    /// Optional configured `[dispatch].helper_model` override for restoring a docked Helper Session.
    pub(super) helper_model: Option<&'a str>,
    /// Optional configured `[dispatch].helper_effort` override for restoring a docked Helper Session.
    pub(super) helper_effort: Option<&'a str>,
}

/// Restores persisted local Sessions and queues remote/local-tmux metadata for adoption, deferring fallback
/// shell spawning whenever saved remote Sessions or adopting remote Hosts are pending.
/// A restored active webview Session gets focus back after the fallback shell, which steals it on spawn.
pub(super) fn restore_startup_sessions(
    runtime: &mut AppRuntime,
    buddies: &mut BuddiesSliverState,
    loaded_state: Option<PersistedSessionsState>,
    options: StartupRestoreOptions<'_>,
    last_error: &mut Option<String>,
) -> RestoredStartupSessions {
    let StartupRestoreOptions {
        home_dir,
        default_sidebar_mode,
        agents,
        dangerously_skip_permissions,
        helper_model,
        helper_effort,
    } = options;
    let uses_local_tmux = runtime.session_backend().uses_local_tmux();
    let has_adopting_remote_hosts = runtime.session_backend().has_adopting_remote_hosts();
    let mut pending_remote_sessions = Vec::new();
    let mut live_saved_session_slots = HashMap::new();
    let mut dismissed_remote_panes = BTreeMap::new();
    let mut saved_remote_roster_hosts = HashSet::new();
    let mut restored_local_count: u64 = 0;
    let mut pending_local_count: u64 = 0;
    let mut max_seen_label_number: u64 = 0;
    let mut restored_sidebar_mode = default_sidebar_mode;
    let mut restored_custom_buddies: Vec<(SessionId, String)> = Vec::new();
    let mut restored_active_webview: Option<SessionId> = None;

    if let Some(state) = loaded_state {
        restored_sidebar_mode = state.sidebar_mode;
        runtime.restore_folders(state.folders);
        let local_host_id = runtime.local_host_id().clone();
        let registered_host_ids: HashSet<HostId> = runtime
            .controller()
            .hosts()
            .iter()
            .map(|host| host.id.clone())
            .collect();
        for (host_id, panes) in state.dismissed_remote_panes {
            if host_id != local_host_id && !panes.is_empty() {
                if registered_host_ids.contains(&host_id) {
                    saved_remote_roster_hosts.insert(host_id.clone());
                }
                dismissed_remote_panes.insert(host_id, panes);
            }
        }
        let mut first_restored_local: Option<SessionId> = None;
        let mut active_restored_local: Option<SessionId> = None;

        for (saved_slot, entry) in state.sessions.into_iter().enumerate() {
            if let Some(label_num) = parse_trailing_session_number(&entry.title) {
                max_seen_label_number = max_seen_label_number.max(label_num);
            }
            let restored_webview = if let Some(surface) = entry.built_in_webview {
                Some(runtime.open_built_in_webview_session(surface))
            } else {
                entry
                    .webview
                    .clone()
                    .map(|target| runtime.open_webview_session(target))
            };
            if let Some(result) = restored_webview {
                match result {
                    Ok((session_id, _)) => {
                        live_saved_session_slots.insert(session_id, saved_slot);
                        if entry.active {
                            active_restored_local = Some(session_id);
                            restored_active_webview = Some(session_id);
                        }
                        if let Err(err) = apply_restored_session_metadata(
                            runtime,
                            &mut buddies.controller,
                            session_id,
                            &entry,
                        ) {
                            owo_mux_core::log_event(
                                owo_mux_core::LogLevel::Error,
                                "startup",
                                None,
                                None,
                                &format!(
                                    "owo-mux failed to restore webview session metadata: {err}"
                                ),
                            );
                        }
                        if let Some(custom_id) = entry.custom_buddy_id.clone() {
                            restored_custom_buddies.push((session_id, custom_id));
                        }
                    }
                    Err(err) => {
                        owo_mux_core::log_event(
                            owo_mux_core::LogLevel::Error,
                            "startup",
                            None,
                            None,
                            &format!(
                                "owo-mux failed to restore webview session `{}`: {err}",
                                entry.title
                            ),
                        );
                        if last_error.is_none() {
                            *last_error = Some(err.to_string());
                        }
                    }
                }
                continue;
            }
            if entry.host_id != local_host_id || uses_local_tmux {
                let keep_for_tmux_adoption = entry.tmux_pane_id.is_some()
                    || (uses_local_tmux && entry.host_id == local_host_id);
                if keep_for_tmux_adoption && registered_host_ids.contains(&entry.host_id) {
                    if entry.host_id == local_host_id {
                        if let Some(next_count) = pending_local_count.checked_add(1) {
                            pending_local_count = next_count;
                        }
                    } else {
                        saved_remote_roster_hosts.insert(entry.host_id.clone());
                    }
                    pending_remote_sessions.push((saved_slot, entry));
                }
                continue;
            }

            let resolved_dir = resolve_restored_working_directory(
                entry.working_directory.as_deref(),
                home_dir,
                Path::is_dir,
            );
            if let Some(saved_dir) = entry.working_directory.as_deref() {
                let expanded_saved =
                    resolve_restored_working_directory(Some(saved_dir), home_dir, |_| true);
                if expanded_saved != resolved_dir {
                    owo_mux_core::log_event(
                        owo_mux_core::LogLevel::Warn,
                        "startup",
                        None,
                        None,
                        &format!(
                            "owo-mux persisted working directory `{saved_dir}` for `{}` no longer exists; falling back to HOME",
                            entry.title
                        ),
                    );
                }
            }

            let login_shell = LocalPtySessionBackend::default_login_shell();
            let local_host = runtime
                .controller()
                .hosts()
                .iter()
                .find(|host| host.id == local_host_id)
                .cloned()
                .unwrap_or_else(|| Host::local(local_host_id.clone(), local_host_id.as_str()));
            let spawn_result = match entry.agent_profile.as_deref().and_then(|profile_id| {
                if entry.is_helper {
                    let owo_cli_binary = resolve_owo_cli_binary();
                    let (resolved_id, spawn_cmd) = resolve_helper_session_spawn_command(
                        agents,
                        profile_id,
                        helper_model,
                        helper_effort,
                        owo_cli_binary.as_deref(),
                        dangerously_skip_permissions,
                        &local_host,
                        &login_shell,
                    );
                    resolved_id.map(|id| (id, spawn_cmd))
                } else {
                    resolve_agent_profile_spawn_command(
                        agents,
                        profile_id,
                        dangerously_skip_permissions,
                        resolved_dir.clone(),
                        &local_host,
                        &login_shell,
                    )
                }
            }) {
                Some((_, spawn_command)) if spawn_command.program.is_some() => {
                    match runtime.spawn_session(
                        &local_host_id,
                        entry.title.clone(),
                        spawn_command.program,
                        spawn_command.args,
                        spawn_command.working_directory,
                    ) {
                        Ok(session_id) => Ok(session_id),
                        Err(err) => {
                            owo_mux_core::log_event(
                                owo_mux_core::LogLevel::Warn,
                                "startup",
                                None,
                                None,
                                &format!(
                                    "owo-mux failed to restore agent profile `{}` for `{}` ({err}); falling back to login shell",
                                    entry.agent_profile.as_deref().unwrap_or_default(),
                                    entry.title
                                ),
                            );
                            runtime.spawn_local_session(entry.title.clone(), resolved_dir)
                        }
                    }
                }
                _ => runtime.spawn_local_session(entry.title.clone(), resolved_dir),
            };

            match spawn_result {
                Ok(session_id) => {
                    live_saved_session_slots.insert(session_id, saved_slot);
                    if !entry.is_helper {
                        if let Some(next_count) = restored_local_count.checked_add(1) {
                            restored_local_count = next_count;
                        }
                        if first_restored_local.is_none() {
                            first_restored_local = Some(session_id);
                        }
                        if entry.active {
                            active_restored_local = Some(session_id);
                        }
                    }
                    if let Err(err) = apply_restored_session_metadata(
                        runtime,
                        &mut buddies.controller,
                        session_id,
                        &entry,
                    ) {
                        owo_mux_core::log_event(
                            owo_mux_core::LogLevel::Error,
                            "startup",
                            None,
                            None,
                            &format!(
                                "owo-mux failed to restore metadata for local session {session_id}: {err}"
                            ),
                        );
                    }
                    if let Some(custom_id) = entry.custom_buddy_id.clone() {
                        restored_custom_buddies.push((session_id, custom_id));
                    }
                }
                Err(err) => {
                    owo_mux_core::log_event(
                        owo_mux_core::LogLevel::Error,
                        "startup",
                        None,
                        None,
                        &format!(
                            "owo-mux failed to restore local session `{}`: {err}",
                            entry.title
                        ),
                    );
                    if last_error.is_none() {
                        *last_error = Some(err.to_string());
                    }
                }
            }
        }

        if let Some(target_focus) = active_restored_local.or(first_restored_local) {
            if let Err(err) = runtime.focus_session(target_focus)
                && last_error.is_none()
            {
                *last_error = Some(err.to_string());
            }
        } else if runtime
            .controller()
            .active_session_id()
            .and_then(|id| runtime.controller().session(id))
            .is_some_and(|session| session.is_helper)
        {
            runtime.clear_active_session();
        }
    }

    if pending_remote_sessions.is_empty() {
        runtime.prune_empty_folders();
    } else {
        let pending_folder_ids: HashSet<&str> = pending_remote_sessions
            .iter()
            .filter_map(|(_, entry)| entry.folder_id.as_deref())
            .collect();
        let stale_folder_ids: Vec<String> = runtime
            .controller()
            .folders()
            .iter()
            .filter(|folder| {
                !pending_folder_ids.contains(folder.id.as_str())
                    && !runtime
                        .controller()
                        .sessions()
                        .iter()
                        .any(|session| session.folder_id.as_deref() == Some(folder.id.as_str()))
            })
            .map(|folder| folder.id.clone())
            .collect();
        for folder_id in stale_folder_ids {
            let _ = runtime.delete_folder(&folder_id);
        }
    }

    let should_spawn_default_local = !uses_local_tmux
        && restored_local_count == 0
        && pending_remote_sessions.is_empty()
        && !has_adopting_remote_hosts;
    if should_spawn_default_local {
        let initial_title = default_shell_label();
        if let Err(err) = runtime.spawn_local_session(initial_title, None)
            && last_error.is_none()
        {
            *last_error = Some(err.to_string());
        }
        if let Some(active_webview) = restored_active_webview
            && let Err(err) = runtime.focus_session(active_webview)
            && last_error.is_none()
        {
            *last_error = Some(err.to_string());
        }
    }
    let startup_fallback_shell_pending = !should_spawn_default_local
        && restored_local_count == 0
        && (!pending_remote_sessions.is_empty() || has_adopting_remote_hosts || uses_local_tmux);

    let highest_index = restored_local_count
        .max(pending_local_count)
        .max(max_seen_label_number);
    let next_label_number = highest_index
        .checked_add(1)
        .unwrap_or(highest_index)
        .max(INITIAL_SESSION_LABEL_NUMBER);
    RestoredStartupSessions {
        pending_remote_sessions,
        live_saved_session_slots,
        next_session_label_number: next_label_number,
        sidebar_mode: restored_sidebar_mode,
        dismissed_remote_panes,
        saved_remote_roster_hosts,
        startup_fallback_shell_pending,
        restored_custom_buddies,
    }
}

/// Reloads `~/.config/owo/mcp-policy.toml` (and `mux.toml` fallback) into the shared live policy.
fn reload_shared_mcp_policy(
    shared_policy: &std::sync::RwLock<McpPolicy>,
    cli_allow_orchestrate: Option<bool>,
) {
    let policy_outcome = load_default_mcp_policy();
    if let McpPolicyLoadOutcome::FailedClosed { reason } = &policy_outcome {
        owo_mux_core::log_event(
            owo_mux_core::LogLevel::Error,
            "startup",
            None,
            None,
            &format!("owo-mux mcp policy failed closed to off: {reason}"),
        );
    }
    let mux_allow_orchestrate = match McpConfig::load_default() {
        Ok(cfg) => cfg.allow_orchestrate,
        Err(err) => {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Error,
                "startup",
                None,
                None,
                &format!("owo-mux mcp policy reload failed reading mux.toml: {err}"),
            );
            Some(false)
        }
    };
    let next = McpPolicy::from_policy_file(
        &policy_outcome,
        cli_allow_orchestrate,
        mux_allow_orchestrate,
    );
    if let Ok(mut guard) = shared_policy.write() {
        *guard = next;
    }
}

/// Reloads `[logging]` from `~/.config/owo/owo.toml` and applies `set_log_level()` live with zero restart.
fn reload_shared_logging_level(trigger: &'static str) {
    let Some(config_dir) = default_owo_config_dir() else {
        return;
    };
    let (cfg, err) = owo_mux_core::load_shared_logging_config_from_config_dir(&config_dir);
    if let Some(err) = err {
        owo_mux_core::log_event(
            owo_mux_core::LogLevel::Warn,
            "logging.reload",
            None,
            None,
            &format!("failed to parse [logging] in owo.toml ({trigger}); keeping defaults: {err}"),
        );
    }
    let configured = cfg.effective_mux_level();
    owo_mux_core::set_log_level(configured);
    let mut fields = serde_json::Map::new();
    fields.insert("trigger".into(), serde_json::Value::String(trigger.into()));
    fields.insert(
        "configured_level".into(),
        serde_json::Value::String(configured.as_str().into()),
    );
    fields.insert(
        "effective_level".into(),
        serde_json::Value::String(owo_mux_core::current_log_level().as_str().into()),
    );
    owo_mux_core::log_structured(
        owo_mux_core::LogLevel::Debug,
        "mux::logging",
        "logging.reloaded",
        None,
        fields,
    );
}

/// Loads `[mcp]` config, resolves `control.sock`, and binds `UnixControlListener` forwarding requests into an `mpsc` channel.
/// Returns `(receiver, listener, startup_error)`; if another live instance already owns the socket, returns `(None, None, None)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn start_control_socket_listener(
    options: &LaunchOptions,
    shared_policy: Arc<std::sync::RwLock<McpPolicy>>,
    ui_heartbeat: Arc<UiHeartbeat>,
    pty_sessions: PtySessionPidProvider,
    stage_hub: Option<Arc<macos_window::StageRectHub>>,
    pty_stream_hub: Arc<owo_mux_core::PtyStreamHub>,
    control_wakeup: WakeupSignal,
    echo_suppressor: Arc<Mutex<EchoSuppressor>>,
    on_config_changed: Option<ConfigChangedCallback>,
    on_ecosystem_state: Option<EcosystemStateCallback>,
    on_speak_event: Option<SpeakEventCallback>,
) -> (
    Option<mpsc::Receiver<PendingControlRequest>>,
    Option<UnixControlListener>,
    Option<String>,
) {
    // Check `[mcp]` configuration first; refuse to bind control.sock if config is invalid (`PROG-075`).
    let config = match McpConfig::load_default() {
        Ok(config) => config,
        Err(err) => return (None, None, Some(err.to_string())),
    };
    let socket_path = match config.resolve_socket_path(options.socket_path.as_deref()) {
        Ok(path) => path,
        Err(err) => return (None, None, Some(err.to_string())),
    };
    let policy_outcome = load_default_mcp_policy();
    if let McpPolicyLoadOutcome::FailedClosed { reason } = &policy_outcome {
        owo_mux_core::log_event(
            owo_mux_core::LogLevel::Error,
            "startup",
            None,
            None,
            &format!("owo-mux mcp policy failed closed to off: {reason}"),
        );
    }
    let policy = McpPolicy::from_policy_file(
        &policy_outcome,
        options.allow_orchestrate,
        config.allow_orchestrate,
    );
    if let Ok(mut guard) = shared_policy.write() {
        *guard = policy;
    }
    let (tx, rx) = mpsc::channel::<PendingControlRequest>();
    let approve_tx = tx.clone();
    let approve_wakeup = control_wakeup.clone();
    let on_card_staged: crate::control_socket::ApprovalStagedCallback = Arc::new(move |_card| {
        if let Ok(target) = OwOUiWebViewTarget::new(OwOUiSurface::Approve, None) {
            let (reply_tx, _reply_rx) = mpsc::sync_channel(1);
            let timed_out = Arc::new(AtomicBool::new(false));
            if let Err(err) = approve_tx.send(PendingControlRequest {
                action: super::control::PendingControlAction::Command(
                    ControlCommand::OpenUiSurface { target },
                ),
                reply: reply_tx,
                timed_out,
            }) {
                owo_mux_core::log_event(
                    owo_mux_core::LogLevel::Error,
                    "startup",
                    None,
                    None,
                    &format!("owo-mux failed to enqueue approve surface request: {err}"),
                );
            }
            approve_wakeup.signal();
        }
    });

    let share_mode_tx = tx.clone();
    let share_mode_wakeup = control_wakeup.clone();
    pty_stream_hub.set_share_mode_listener(Arc::new(move |session_id, _share_mode| {
        let (reply_tx, _reply_rx) = mpsc::sync_channel(1);
        let timed_out = Arc::new(AtomicBool::new(false));
        let _ = share_mode_tx.send(PendingControlRequest {
            action: super::control::PendingControlAction::PtyStreamShareMode { session_id },
            reply: reply_tx,
            timed_out,
        });
        share_mode_wakeup.signal();
    }));

    let stdin_tx = tx.clone();
    let stdin_wakeup = control_wakeup.clone();
    let pty_stream_bridge = crate::control_socket::PtyStreamBridge {
        hub: pty_stream_hub,
        write_stdin: Arc::new(move |session_id, bytes| {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            let timed_out = Arc::new(AtomicBool::new(false));
            stdin_tx
                .send(PendingControlRequest {
                    action: super::control::PendingControlAction::PtyStreamStdin {
                        session_id,
                        bytes,
                    },
                    reply: reply_tx,
                    timed_out: Arc::clone(&timed_out),
                })
                .map_err(|_| {
                    CoreError::backend("pty_stream_attach", "UI loop is no longer running")
                })?;
            stdin_wakeup.signal();
            match reply_rx.recv_timeout(CONTROL_COMMAND_REPLY_TIMEOUT) {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(ControlError::Core(err))) => Err(err),
                Ok(Err(err)) => Err(CoreError::backend("pty_stream_attach", err.to_string())),
                Err(_) => {
                    timed_out.store(true, Ordering::SeqCst);
                    Err(CoreError::backend(
                        "pty_stream_attach",
                        "timed out forwarding stdin to host session",
                    ))
                }
            }
        }),
        approvals_dir: crate::owod_client::default_approvals_dir(),
    };

    match UnixControlListener::bind_with_shared_policy_and_pty_stream(
        socket_path,
        shared_policy,
        ui_heartbeat,
        pty_sessions,
        stage_hub,
        Some(pty_stream_bridge),
        Some(on_card_staged),
        echo_suppressor,
        on_config_changed,
        on_ecosystem_state,
        on_speak_event,
        !options.headless,
        move |command| {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            let timed_out = Arc::new(AtomicBool::new(false));
            tx.send(PendingControlRequest {
                action: super::control::PendingControlAction::Command(command),
                reply: reply_tx,
                timed_out: Arc::clone(&timed_out),
            })
            .map_err(|_| {
                ControlError::ExecutionFailed("OwO Mux UI loop is no longer running".into())
            })?;
            control_wakeup.signal();
            match reply_rx.recv_timeout(CONTROL_COMMAND_REPLY_TIMEOUT) {
                Ok(result) => result,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    timed_out.store(true, Ordering::SeqCst);
                    Err(ControlError::ExecutionFailed(
                        "timed out waiting for OwO Mux UI to handle control command".into(),
                    ))
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    timed_out.store(true, Ordering::SeqCst);
                    Err(ControlError::ExecutionFailed(
                        "OwO Mux UI loop closed before handling control command".into(),
                    ))
                }
            }
        },
    ) {
        Ok(listener) => (Some(rx), Some(listener), None),
        Err(ControlError::AlreadyListening { path }) => {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Error,
                "startup",
                None,
                None,
                &format!(
                    "owo-mux control socket already owned by a live instance at {}; skipping bind",
                    path.display()
                ),
            );
            (None, None, None)
        }
        Err(err) => (None, None, Some(err.to_string())),
    }
}

/// Loads persisted `AppSettings` on startup, degrading gracefully to defaults on missing or corrupt files (`PROG-074`).
pub(super) fn restore_startup_settings(path: Option<&Path>) -> AppSettings {
    let Some(path) = path else {
        return AppSettings::default();
    };
    let (settings, err) = load_app_settings_or_default(path);
    if let Some(err) = err {
        owo_mux_core::log_event(
            owo_mux_core::LogLevel::Error,
            "startup",
            None,
            None,
            &format!(
                "owo-mux failed to load persisted settings ({}): {err}; using defaults",
                path.display()
            ),
        );
    }
    settings
}

/// Loads persisted ambient sliver visibility and preset on startup, defaulting to visible Harmonic Ribbons.
pub(super) fn restore_startup_ambient_state(path: Option<&Path>) -> AmbientSliverState {
    let Some(path) = path else {
        return AmbientSliverState::default();
    };
    match load_ambient_state(path) {
        Ok(Some(state)) => state,
        Ok(None) => AmbientSliverState::default(),
        Err(err) => {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Error,
                "startup",
                None,
                None,
                &format!(
                    "owo-mux failed to load persisted ambient state ({}): {err}; using defaults",
                    path.display()
                ),
            );
            AmbientSliverState::default()
        }
    }
}

/// Enables default lid-safe Keep Alive on startup, returning any OS assertion error message without crashing (`RULE-025`).
pub(super) fn enable_startup_keep_alive<P: PowerAssertion>(
    keep_alive: &mut KeepAliveController<P>,
) -> Option<String> {
    match keep_alive.enable() {
        Ok(_) => None,
        Err(err) => Some(err.to_string()),
    }
}

impl CockpitShell {
    /// Initializes the desktop shell with default launch options.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_with_options(LaunchOptions::default(), window, cx)
    }

    /// Initializes the desktop shell, restores persisted local Sessions (or spawns a default local PTY Session),
    /// starts the `0o600` control Unix domain socket listener, and arms event-driven PTY/control wakeups and deadline timers.
    pub fn new_with_options(
        options: LaunchOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let main_window_id = macos_window::cg_window_id_from_window(window);
        let initial_size = TerminalSize::new_clamped(
            INITIAL_TERMINAL_COLS,
            INITIAL_TERMINAL_ROWS,
            INITIAL_CELL_WIDTH_PX,
            INITIAL_CELL_HEIGHT_PX,
        );
        let mut last_error: Option<String> = None;
        let host_config_path = OwoMuxConfig::default_path();
        let loaded_config = match OwoMuxConfig::load_default() {
            Ok(config) => config,
            Err(err) => {
                owo_mux_core::log_event(
                    owo_mux_core::LogLevel::Warn,
                    "config.load",
                    None,
                    None,
                    &format!("failed to load mux.toml host config; falling back to defaults: {err}"),
                );
                last_error = Some(err.to_string());
                OwoMuxConfig::default()
            }
        };
        let (pty_wakeup_signal, pty_wakeup_rx) = wakeup_channel();
        let (control_wakeup_signal, control_wakeup_rx) = wakeup_channel();
        let home_dir = std::env::var("HOME")
            .ok()
            .filter(|home| !home.trim().is_empty());
        let sessions_state_path = home_dir
            .as_deref()
            .map(|home| default_sessions_state_path(Path::new(home)));
        let local_host_config = loaded_config.resolved_local_host();
        let local_host = local_host_config.to_host();
        let effective_remote_hosts = loaded_config.effective_remote_hosts();
        let configured_remote_host_ids: HashSet<HostId> = effective_remote_hosts
            .iter()
            .map(|cfg| cfg.id.clone())
            .collect();
        let has_adopting_remote_hosts = effective_remote_hosts
            .iter()
            .any(|cfg| cfg.adopt_existing_sessions);
        let loaded_sessions_state = load_startup_sessions_state(sessions_state_path.as_deref());
        let bootstrap_local_tmux = should_bootstrap_local_tmux_session(
            loaded_sessions_state.as_ref(),
            &local_host.id,
            &configured_remote_host_ids,
            has_adopting_remote_hosts,
        );
        let (tickets_config, config_error) = match load_tickets_config() {
            Ok(config) => (config, None),
            Err(err) => (TicketsConfig::default(), Some(err.to_string())),
        };
        let terminal_bridge_config = match TerminalBridgeConfig::load_default() {
            Ok(config) => config,
            Err(err) => {
                if last_error.is_none() {
                    last_error = Some(err.to_string());
                }
                TerminalBridgeConfig::default()
            }
        };
        let terminal_bridge = TerminalBridgeController::start_if_enabled(terminal_bridge_config);
        let bridges_config = match BridgesConfig::load_default() {
            Ok(config) => config,
            Err(err) => {
                if last_error.is_none() {
                    last_error = Some(err.to_string());
                }
                BridgesConfig::default()
            }
        };
        let configured_apps = match load_default_configured_mux_apps() {
            Ok(apps) => apps,
            Err(err) => {
                if last_error.is_none() {
                    last_error = Some(err.to_string());
                }
                Vec::new()
            }
        };
        let scrubbed_env_vars = tickets_config.agents.all_scrub_env_vars();
        let extra_telemetry_keywords = tickets_config.agents.all_telemetry_keywords();
        let installed_agents = detect_installed_agents(&tickets_config.agents);
        let local_backend = LocalSessionBackend::from_config_with_wakeup_bootstrap_and_scrub_env(
            &local_host_config,
            pty_wakeup_signal.clone(),
            bootstrap_local_tmux,
            scrubbed_env_vars,
        );
        let multi_backend =
            MultiHostSessionBackend::with_local_backend(local_host.id.clone(), local_backend);
        let mut runtime = CockpitRuntime::new(
            local_host,
            AppSessionBackend::live(multi_backend),
            initial_size,
            AppTerminalBackend::new_live,
        );
        runtime.set_extra_telemetry_keywords(extra_telemetry_keywords);

        let mut remote_host_configs: HashMap<HostId, RemoteHostConfig> = HashMap::new();
        let mut ordered_remote_host_configs: Vec<RemoteHostConfig> = Vec::new();
        for remote_host_config in effective_remote_hosts {
            let host = remote_host_config.to_host();
            let host_id = host.id.clone();
            // Construct remote backend BEFORE registering Host in controller (PROG-064).
            let remote_backend = match RemoteTmuxSessionBackend::new_with_wakeup(
                remote_host_config.clone(),
                pty_wakeup_signal.clone(),
            ) {
                Ok(backend) => backend,
                Err(err) => {
                    if last_error.is_none() {
                        last_error = Some(err.to_string());
                    }
                    continue;
                }
            };
            if let Err(err) = runtime.register_host(host) {
                if last_error.is_none() {
                    last_error = Some(err.to_string());
                }
                continue;
            }
            remote_host_configs.insert(host_id.clone(), remote_host_config.clone());
            ordered_remote_host_configs.push(remote_host_config.clone());
            runtime
                .session_backend_mut()
                .add_remote_host(host_id, remote_backend);
        }

        let mut tickets = TicketsPanelState::new(tickets_config, config_error);
        tickets.installed_agents = installed_agents;
        if !ordered_remote_host_configs.is_empty() {
            tickets.source = Arc::new(GhTicketSource::with_prioritized_remote_hosts(
                &ordered_remote_host_configs,
                Some(&tickets.config.default_host),
            ));
        }

        let mut buddies = BuddiesSliverState::new();
        let session_history_path = home_dir
            .as_deref()
            .map(|home| default_session_history_path(Path::new(home)));
        let (session_history, session_history_persist_enabled) =
            restore_startup_session_history(session_history_path.as_deref());
        let ambient_state_path = home_dir
            .as_deref()
            .map(|home| default_ambient_state_path(Path::new(home)));
        let settings_path = home_dir
            .as_deref()
            .map(|home| default_settings_path(Path::new(home)));
        let mut app_settings = restore_startup_settings(settings_path.as_deref());
        sync_app_settings_terminal_font_size(&mut app_settings);
        let user_terminal_overrides = app_settings.terminal.diff_from_defaults();
        let ghostty_candidates = home_dir
            .as_deref()
            .map(|home| owo_mux_core::default_ghostty_config_paths(Path::new(home)))
            .unwrap_or_default();
        let ghostty_overlay =
            ambient_theme::load_ghostty_overlay_from_candidates(&ghostty_candidates);
        app_settings.terminal = owo_mux_core::resolve_effective_terminal_settings(
            ghostty_overlay.as_ref(),
            &user_terminal_overrides,
        );
        app_settings.terminal_font_size_px = app_settings.terminal.font_size_px;
        let (theme_preset, mut theme_colors) = match apply_startup_app_settings(
            &mut runtime,
            &mut buddies.controller,
            &app_settings,
        ) {
            Ok(theme) => theme,
            Err(err) => {
                if last_error.is_none() {
                    last_error = Some(err.to_string());
                }
                (ThemePreset::default(), ThemeColors::default())
            }
        };
        let (assets, startup_selections) = match home_dir
            .as_deref()
            .map(|home| default_assets_dir(Path::new(home)))
        {
            Some(dir) => {
                let registry = match AssetRegistry::load_from_dir(&dir) {
                    Ok(reg) => reg,
                    Err(err) => {
                        owo_mux_core::log_event(
                            owo_mux_core::LogLevel::Error,
                            "startup",
                            None,
                            None,
                            &format!(
                                "owo-mux failed to load local assets registry ({}): {err}",
                                dir.display()
                            ),
                        );
                        AssetRegistry::in_memory()
                    }
                };
                let selections = match AssetRegistry::load_selections(&dir) {
                    Ok(sel) => sel,
                    Err(err) => {
                        owo_mux_core::log_event(
                            owo_mux_core::LogLevel::Error,
                            "startup",
                            None,
                            None,
                            &format!(
                                "owo-mux failed to load asset selections ({}): {err}",
                                dir.display()
                            ),
                        );
                        ActiveAssetSelections::default()
                    }
                };
                (registry, selections)
            }
            None => (AssetRegistry::in_memory(), ActiveAssetSelections::default()),
        };
        let mut custom_buddy_characters: BTreeMap<String, Arc<CustomBuddyCharacter>> =
            BTreeMap::new();
        for (id, asset) in assets.buddies() {
            match asset.to_character(decode_custom_buddy_png) {
                Ok(character) => {
                    custom_buddy_characters.insert(id.clone(), character);
                }
                Err(err) => {
                    owo_mux_core::log_event(
                        owo_mux_core::LogLevel::Error,
                        "startup",
                        None,
                        None,
                        &format!("owo-mux failed to decode custom buddy `{id}`: {err}"),
                    );
                }
            }
        }
        let local_buddy_packs = decode_visible_local_buddy_packs(
            assets.packs(),
            app_settings.easter_egg_packs_unlocked,
        );
        let custom_palette_id = startup_selections
            .palette_id
            .filter(|id| assets.palette(id).is_some());
        if let Some(ref palette_id) = custom_palette_id
            && let Some(palette) = assets.palette(palette_id)
        {
            theme_colors = palette
                .colors
                .with_attention_color(app_settings.attention_color);
            runtime.apply_terminal_config(app_settings.terminal.to_vt_config(&theme_colors));
        }
        if let Some(ref pack_id) = startup_selections.workspace_pack_id
            && let Some(pack) = local_buddy_packs.iter().find(|p| p.id() == pack_id)
        {
            buddies
                .controller
                .set_active_local_pack(Some(Arc::clone(pack)));
        }
        if let Some(ref buddy_id) = startup_selections.workspace_buddy_id
            && let Some(character) = resolve_buddy_character_by_id(
                &custom_buddy_characters,
                &local_buddy_packs,
                buddy_id,
            )
        {
            buddies.controller.set_active_custom_buddy(Some(character));
        }
        let mut initial_ambient_state =
            restore_startup_ambient_state(ambient_state_path.as_deref());
        let startup_custom_ambient = initial_ambient_state
            .custom_ambient_id()
            .and_then(|id| assets.ambient(id))
            .cloned()
            .map(Arc::new);
        if initial_ambient_state.custom_ambient_id().is_some() && startup_custom_ambient.is_none() {
            initial_ambient_state.set_custom_ambient_id(None);
        }
        let shared_defaults = default_owo_config_dir()
            .map(|dir| {
                let (cfg, err) = owo_mux_core::load_shared_defaults_config_from_config_dir(&dir);
                if let Some(err) = err {
                    eprintln!("owo-mux: startup [defaults] parse warning (owo.toml): {err}");
                }
                cfg
            })
            .unwrap_or_default();
        let RestoredStartupSessions {
            pending_remote_sessions,
            live_saved_session_slots,
            next_session_label_number,
            sidebar_mode,
            dismissed_remote_panes,
            saved_remote_roster_hosts,
            startup_fallback_shell_pending,
            restored_custom_buddies,
        } = restore_startup_sessions(
            &mut runtime,
            &mut buddies,
            loaded_sessions_state,
            StartupRestoreOptions {
                home_dir: home_dir.as_deref(),
                default_sidebar_mode: app_settings.default_sidebar_mode.to_sidebar_mode(),
                agents: &tickets.config.agents,
                dangerously_skip_permissions: app_settings.dangerously_skip_permissions,
                helper_model: resolve_helper_model(&tickets.config, &shared_defaults),
                helper_effort: tickets.config.helper_effort.as_deref(),
            },
            &mut last_error,
        );
        for (session_id, custom_id) in restored_custom_buddies {
            if let Some(character) = resolve_buddy_character_by_id(
                &custom_buddy_characters,
                &local_buddy_packs,
                &custom_id,
            ) {
                buddies
                    .controller
                    .set_custom_character_override(session_id, character);
            }
        }
        let last_sessions_cwd_hash = compute_sessions_cwd_hash(runtime.controller(), |id| {
            runtime.session_backend().session_tmux_pane_id(id).is_some()
        });
        let window_is_active = window.is_window_active();
        if let Err(err) = runtime.set_window_focused(window_is_active)
            && last_error.is_none()
        {
            last_error = Some(err.to_string());
        }

        let mut keep_alive = KeepAliveController::new(AppPowerAssertion::live());
        let keep_alive_error = if app_settings.keep_alive_enabled {
            let err = enable_startup_keep_alive(&mut keep_alive);
            if let Some(ref err_msg) = err {
                owo_mux_core::log_event(
                    owo_mux_core::LogLevel::Error,
                    "startup",
                    None,
                    None,
                    &format!("owo-mux failed to enable default Keep Alive assertion: {err_msg}"),
                );
            }
            err
        } else {
            None
        };
        let keep_alive_enabled_since = keep_alive.is_enabled().then(Instant::now);

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);
        let window_handle = window.window_handle();
        let ui_heartbeat = Arc::new(UiHeartbeat::new_now());
        let hang_heartbeat = Arc::clone(&ui_heartbeat);
        if let Err(err_msg) = hang_detector::install_on_current_thread(
            hang_detector::DEFAULT_HANG_THRESHOLD,
            move |report| {
                owo_mux_core::log_event(
                    owo_mux_core::LogLevel::Error,
                    "startup.hang",
                    None,
                    None,
                    &format!("{report}"),
                );
                hang_heartbeat.record_ui_hang();
            },
        ) {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Error,
                "startup",
                None,
                None,
                &format!("owo-mux hang detector unavailable: {err_msg}"),
            );
        }

        let activation_subscription = cx.observe_window_activation(window, |shell, window, cx| {
            let was_active = shell.window_is_active;
            let is_active = window.is_window_active();
            shell.window_is_active = is_active;
            shell.ambient_sliver.set_window_active(is_active);
            if !is_active {
                shell.mouse_hidden_while_typing = false;
                for role in [TerminalPaneRole::Center, TerminalPaneRole::Helper] {
                    shell
                        .pane_entity(role)
                        .update(cx, |pane, _| pane.clear_cursor_blink());
                    shell.release_reported_mouse_and_end_interaction(role, cx);
                }
                shell.status_bar_breathing_next_ms = None;
                shell.close_command_palette_on_blur();
                shell.sidebar_drag = None;
                shell.close_button_hold = None;
                shell.sidebar_context_menu = None;
                shell.tickets.dismiss_runbook_popover();
                shell.dismiss_artifact_hover_preview_internal();
                if shell.right_drawer_resize.end_drag() {
                    shell.artifact_panel.invalidate_bounds();
                }
                shell.frame_drain_generation = shell.frame_drain_generation.wrapping_add(1);
                shell.active_frame_drain = None;
                if shell.pty_drain_pending_for_frame {
                    shell.pty_drain_pending_for_frame = false;
                    shell.pty_wakeup_signal.signal();
                }
            }
            let now_ms = shell.elapsed_ms();
            if is_active {
                shell.reset_focused_pane_cursor_blink_solid(now_ms, cx);
            }
            shell.runtime.set_timestamp_ms(now_ms);
            if let Err(err) = shell.runtime.set_window_focused(is_active) {
                shell.set_last_error("startup.window_focus", err.to_string());
            }
            if !was_active && is_active {
                if shell.is_tickets_visible() {
                    shell.maybe_auto_refresh_stale_tickets(cx);
                }
                shell.maybe_refresh_active_daily_audit(false, cx);
            }
            shell.sync_stage_rect_from_window(window);
            shell.stage_rect_hub.update_window_active(is_active);
            shell.sync_status_bar_usage_poll_task(cx);
            shell.sync_system_monitor_poll_lifecycle(cx);
            shell.reschedule_deadline_timer(cx);
            cx.notify();
        });
        let window_bounds_subscription = cx.observe_window_bounds(window, |shell, window, cx| {
            shell.sync_stage_rect_from_window(window);
            shell.notify_panels(
                PanelDirtyMask::TERMINAL.union(PanelDirtyMask::RIGHT_DRAWER),
                cx,
            );
        });

        let pty_wakeup_for_task = pty_wakeup_signal.clone();
        let pty_wakeup_task = cx.spawn(async move |this, cx| {
            loop {
                pty_wakeup_rx.wait().await;
                let step = this.update(cx, |shell, cx| {
                    shell.ui_heartbeat.record_now();
                    let frame_drain_fresh =
                        shell.active_frame_drain.is_some_and(|(_, armed_at)| {
                            armed_at.elapsed() < FRAME_DRAIN_STALE_TIMEOUT
                        });
                    if shell.window_is_active && frame_drain_fresh {
                        shell.pty_drain_pending_for_frame = true;
                        return None;
                    }
                    shell.active_frame_drain = None;
                    let drained_any = shell.drain_pty_events_and_side_effects(cx);
                    if shell.window_is_active && drained_any {
                        let generation = shell.frame_drain_generation;
                        shell.active_frame_drain = Some((generation, Instant::now()));
                        Some(generation)
                    } else {
                        None
                    }
                });
                let Ok(frame_to_arm) = step else {
                    break;
                };
                if let Some(generation) = frame_to_arm {
                    let frame_entity = this.clone();
                    let frame_wakeup = pty_wakeup_for_task.clone();
                    if let Err(err) = window_handle.update(cx, |_root, window, _cx| {
                        arm_next_frame_drain(window, frame_entity, frame_wakeup, generation);
                    }) {
                        owo_mux_core::log_event(
                            owo_mux_core::LogLevel::Error,
                            "startup",
                            None,
                            None,
                            &format!("owo-mux failed to arm next-frame PTY drain: {err}"),
                        );
                        let _ = this.update(cx, |shell, _cx| {
                            if shell
                                .active_frame_drain
                                .is_some_and(|(active_gen, _)| active_gen == generation)
                            {
                                shell.active_frame_drain = None;
                            }
                        });
                    }
                } else if pty_wakeup_for_task.is_pending() {
                    // Yield between occluded/background PTY burst drains so AppKit and `control.sock` stay responsive.
                    cx.background_executor()
                        .timer(OCCLUDED_BURST_COALESCE_INTERVAL)
                        .await;
                }
            }
        });

        let control_wakeup_task = cx.spawn(async move |this, cx| {
            loop {
                control_wakeup_rx.wait().await;
                let keep_running = this.update(cx, |shell, cx| {
                    shell.ui_heartbeat.record_now();
                    let mut changed = shell.drain_control_commands(cx);
                    changed |= shell.drain_built_in_webview_messages(cx);
                    changed |= shell.reconcile_dead_adopted_external_apps(cx);
                    shell.drain_native_file_drops(cx);
                    if changed {
                        cx.notify();
                    }
                });
                if keep_running.is_err() {
                    break;
                }
            }
        });

        let stage_rect_hub = Arc::new(macos_window::StageRectHub::new_with_wakeup(
            std::process::id(),
            Some(control_wakeup_signal.clone()),
        ));
        stage_rect_hub.update_window_active(window_is_active);
        stage_rect_hub.update_window_and_frontmost(
            macos_window::query_window_stage_metrics(window),
            macos_window::query_frontmost_application(),
        );
        stage_rect_hub.update_sessions(
            runtime.controller().active_session_id(),
            runtime
                .controller()
                .sessions()
                .iter()
                .map(|session| (session.id, session.external_app.clone())),
        );
        let stage_workspace_observer =
            macos_window::StageWorkspaceObserver::attach(window, Arc::clone(&stage_rect_hub));
        let terminal_drop_bridge = Arc::new(macos_window::TerminalDropBridge::new(
            control_wakeup_signal.clone(),
        ));
        let terminal_drop_observer =
            macos_window::TerminalDropObserver::attach(window, Arc::clone(&terminal_drop_bridge));
        if terminal_drop_observer.is_none() {
            let msg =
                "failed to attach macOS TerminalDropObserver; native drag-and-drop bridge disabled";
            owo_mux_core::log_event(owo_mux_core::LogLevel::Warn, "dnd.attach", None, None, msg);
        }

        let mut center_webview = CenterStageWebViewHost::new(theme_colors, false);
        let built_in_ipc_wakeup = control_wakeup_signal.clone();
        center_webview.set_ipc_wakeup(Arc::new(move || {
            built_in_ipc_wakeup.signal();
        }));

        let helper_session_ids = Arc::new(Mutex::new(runtime.controller().helper_session_ids()));
        let raw_pty_sessions = runtime.session_backend().active_pty_sessions_provider();
        let helper_ids_for_socket = Arc::clone(&helper_session_ids);
        let pty_sessions: crate::control_socket::PtySessionPidProvider = Arc::new(move || {
            let mut snapshot = raw_pty_sessions()?;
            let helpers = helper_ids_for_socket.lock().ok()?;
            snapshot.helper_session_ids = helpers.clone();
            Some(snapshot)
        });
        let echo_suppressor = Arc::new(Mutex::new(EchoSuppressor::new()));
        let shared_policy = Arc::new(std::sync::RwLock::new(McpPolicy::default()));
        let cli_allow_orchestrate = options.allow_orchestrate;
        let (config_reload_tx, config_reload_rx) = mpsc::channel::<ConfigReloadEvent>();
        let owod_reload_tx = config_reload_tx.clone();
        let owod_reload_wakeup = control_wakeup_signal.clone();
        let owod_policy = Arc::clone(&shared_policy);
        let on_config_changed: ConfigChangedCallback = Arc::new(move |params| {
            if params.file == owo_mux_core::OWO_SHARED_CONFIG_FILE_NAME {
                reload_shared_logging_level("owod");
            }
            if params.file == owo_mux_core::MCP_POLICY_FILENAME
                || params.file == MUX_CONFIG_FILE_NAME
            {
                reload_shared_mcp_policy(&owod_policy, cli_allow_orchestrate);
            }
            let _ = owod_reload_tx.send(ConfigReloadEvent {
                file: params.file.clone(),
                blake3: params.blake3.clone(),
            });
            owod_reload_wakeup.signal();
        });
        let (ecosystem_state_tx, ecosystem_state_rx) = mpsc::channel::<Vec<EcosystemStatusBadge>>();
        let owod_ecosystem_wakeup = control_wakeup_signal.clone();
        let on_ecosystem_state: EcosystemStateCallback = Arc::new(move |cache| {
            let _ = ecosystem_state_tx.send(cache.project_badges(Some("mux")));
            owod_ecosystem_wakeup.signal();
        });
        let (speak_event_tx, speak_event_rx) = mpsc::channel::<SpeakEventUpdate>();
        let owod_speak_wakeup = control_wakeup_signal.clone();
        let on_speak_event: SpeakEventCallback = Arc::new(move |update| {
            let _ = speak_event_tx.send(update.clone());
            owod_speak_wakeup.signal();
        });
        let (control_rx, control_listener, control_error) = start_control_socket_listener(
            &options,
            Arc::clone(&shared_policy),
            Arc::clone(&ui_heartbeat),
            pty_sessions,
            Some(Arc::clone(&stage_rect_hub)),
            runtime.pty_stream_hub(),
            control_wakeup_signal.clone(),
            Arc::clone(&echo_suppressor),
            Some(on_config_changed),
            Some(on_ecosystem_state),
            Some(on_speak_event),
        );
        let config_watcher = default_owo_config_dir().and_then(|config_dir| {
            let kq_reload_tx = config_reload_tx.clone();
            let kq_reload_wakeup = control_wakeup_signal.clone();
            let kq_policy = Arc::clone(&shared_policy);
            match ConfigDirWatcher::spawn(
                config_dir,
                Arc::clone(&echo_suppressor),
                Arc::new(move |event| {
                    if event.file == owo_mux_core::OWO_SHARED_CONFIG_FILE_NAME {
                        reload_shared_logging_level("kqueue");
                    }
                    if event.file == owo_mux_core::MCP_POLICY_FILENAME
                        || event.file == MUX_CONFIG_FILE_NAME
                    {
                        reload_shared_mcp_policy(&kq_policy, cli_allow_orchestrate);
                    }
                    let _ = kq_reload_tx.send(event);
                    kq_reload_wakeup.signal();
                }),
            ) {
                Ok(watcher) => Some(watcher),
                Err(err) => {
                    owo_mux_core::log_event(
                        owo_mux_core::LogLevel::Warn,
                        "startup",
                        None,
                        None,
                        &format!("owo-mux config kqueue watcher disabled: {err}"),
                    );
                    None
                }
            }
        });
        let ghostty_watcher = (!ghostty_candidates.is_empty())
            .then(|| {
                let ghostty_reload_tx = config_reload_tx.clone();
                let ghostty_reload_wakeup = control_wakeup_signal.clone();
                match GhosttyConfigWatcher::spawn(
                    ghostty_candidates.clone(),
                    Arc::new(move |event| {
                        let _ = ghostty_reload_tx.send(event);
                        ghostty_reload_wakeup.signal();
                    }),
                ) {
                    Ok(watcher) => Some(watcher),
                    Err(err) => {
                        owo_mux_core::log_event(
                            owo_mux_core::LogLevel::Warn,
                            "startup",
                            None,
                            None,
                            &format!("owo-mux Ghostty config kqueue watcher disabled: {err}"),
                        );
                        None
                    }
                }
            })
            .flatten();
        let ghostty_config = ambient_theme::GhosttyConfigOverlayState {
            candidate_paths: ghostty_candidates,
            overlay: ghostty_overlay,
            user_overrides: user_terminal_overrides,
            _watcher: ghostty_watcher,
        };
        if let Some(err_msg) = control_error {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Error,
                "startup",
                None,
                None,
                &format!("owo-mux control socket startup error: {err_msg}"),
            );
            if last_error.is_none() {
                last_error = Some(err_msg);
            }
        }

        let mut artifact_panel = ArtifactPanelHost::new();
        artifact_panel.set_visible(runtime.controller().is_panel_visible(PanelSlot::Artifact));
        let mut artifact_preview_host = ArtifactPanelHost::new();
        artifact_preview_host.set_visible(false);
        let tickets_was_visible = runtime.controller().is_panel_visible(PanelSlot::Tickets);
        let artifacts_was_visible = runtime.controller().is_panel_visible(PanelSlot::Artifact);
        let mut ambient_sliver = AmbientSliverHost::new(initial_ambient_state, window_is_active);
        if let Some(spec) = startup_custom_ambient {
            ambient_sliver.set_custom_ambient(spec);
        }

        let (power_env_wakeup_signal, power_env_wakeup_rx) = wakeup_channel();
        let power_env_wakeup_task = cx.spawn(async move |this, cx| {
            loop {
                power_env_wakeup_rx.wait().await;
                let keep_running = this.update(cx, |shell, cx| {
                    if shell.keep_alive.is_enabled() {
                        shell.trigger_keep_alive_environment_probe(cx);
                    }
                });
                if keep_running.is_err() {
                    break;
                }
            }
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
        if runtime.controller().active_session_id().is_some() {
            center_terminal_pane.read(cx).focus_handle().focus(window);
        }

        let mut shell = Self {
            runtime,
            buddies,
            window_is_active,
            keep_alive,
            keep_alive_enabled_since,
            keep_alive_error,
            power_env_observer: None,
            power_env_wakeup_signal,
            _power_env_wakeup_task: power_env_wakeup_task,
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
            sidebar_drag: None,
            sidebar_item_spans: Rc::new(RefCell::new(Vec::new())),
            sessions_state_path,
            session_history_path,
            session_history,
            session_history_persist_enabled,
            pending_remote_sessions,
            live_saved_session_slots,
            user_reordered_sessions: false,
            pruned_remote_hosts: HashSet::new(),
            dismissed_remote_panes,
            saved_remote_roster_hosts,
            unadopted_remote_panes: Vec::new(),
            startup_fallback_shell_pending,
            user_switched_session: false,
            persisted_on_shutdown: false,
            persistence_worker: PersistenceWorker::new(),
            clipboard_writer: ClipboardWriter::new(),
            terminal_bridge,
            last_sessions_cwd_hash,
            sessions_cwd_dirty_since_ms: None,
            next_session_label_number,
            artifact_panel,
            center_webview,
            owo_cli_installed: resolve_owo_cli_binary().is_some(),
            configured_apps,
            artifact_preview_host,
            artifact_snapshotter: OffscreenArtifactSnapshotter::new(),
            artifact_snapshot_cache: ArtifactSnapshotCache::default(),
            artifact_hover_preview: ArtifactHoverPreviewState::new(),
            artifact_section_collapse: SessionSectionCollapseState::default(),
            artifact_preview_timer_task: None,
            artifact_preview_snapshot_task: None,
            ambient_sliver,
            ambient_state_path,
            settings_path,
            host_config_path,
            app_settings,
            assets,
            custom_palette_id,
            custom_buddy_characters,
            local_buddy_packs,
            remote_artifact_cache: None,
            cached_remote_artifacts: HashMap::new(),
            remote_artifact_fetch: RemoteArtifactFetchTracker::new(),
            in_flight_artifact_shares: HashSet::new(),
            right_drawer_resize: RightPanelResizeState::new(),
            last_error,
            last_toasted_error: None,
            toasts: ToastCenter::new(),
            bell_player: AppBellPlayer::live(),
            tickets,
            tickets_was_visible,
            artifacts_was_visible,
            artifact_probe_task: None,
            artifact_probe_generation: 0,
            in_flight_artifact_probe_session: None,
            artifacts_refreshing: false,
            artifacts_refresh_pulse_task: None,
            remote_host_configs,
            last_active_session_cwd: None,
            theme_preset,
            theme_colors,
            registered_wasm_panels: BTreeMap::new(),
            active_wasm_panel_id: None,
            active_context_override: None,
            shared_defaults,
            in_flight_dispatches: HashSet::new(),
            in_flight_coordinated_dispatches: HashSet::new(),
            in_flight_audit_nudges: HashSet::new(),
            daily_audit_by_key: HashMap::new(),
            daily_audit_in_flight: HashSet::new(),
            daily_audit_reprobe_task: None,
            next_file_drop_sequence: INITIAL_FILE_DROP_SEQUENCE,
            in_flight_remote_drops: BTreeMap::new(),
            native_drag_hover_target: None,
            terminal_drop_bridge,
            _terminal_drop_observer: terminal_drop_observer,
            pending_terminal_focus: false,
            pending_helper_focus: false,
            window_handle,
            main_window_id,
            ui_heartbeat,
            control_rx,
            _control_listener: control_listener,
            echo_suppressor,
            config_reload_rx: Some(config_reload_rx),
            ecosystem_state_rx: Some(ecosystem_state_rx),
            speak_event_rx: Some(speak_event_rx),
            ecosystem_badges: Vec::new(),
            last_owod_live_state: None,
            _config_watcher: config_watcher,
            ghostty_config,
            helper_session_ids,
            stage_rect_hub,
            _stage_workspace_observer: stage_workspace_observer,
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
            _pty_wakeup_task: pty_wakeup_task,
            _control_wakeup_task: control_wakeup_task,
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
            status_bar_usage_by_host: BTreeMap::new(),
            last_system_metrics_by_host: BTreeMap::new(),
            status_bar_agent_context_by_session: HashMap::new(),
            status_bar_agent_context_polled_at: HashMap::new(),
            claude_hook_seen_by_session: {
                if let Some(home) = std::env::var_os("HOME").filter(|raw| !raw.is_empty()) {
                    clear_claude_hook_telemetry_dir_in_home(Path::new(&home));
                }
                HashMap::new()
            },
            last_claude_hook_poll_ms: 0,
            status_bar_usage_poll_task: None,
            status_bar_usage_poll_host_id: None,
            status_bar_usage_poll_provider: None,
            status_bar_usage_poll_session_id: None,
            status_bar_usage_poll_generation: 0,
            manual_refresh_task: None,
            manual_refresh_generation: 0,
            sim_mode: false,
            #[cfg(any(test, feature = "sim-harness"))]
            sim_system_metrics: BTreeMap::new(),
            #[cfg(any(test, feature = "sim-harness"))]
            sim_epoch_ms: 0,
            #[cfg(any(test, feature = "sim-harness"))]
            _sim_artifact_temp_dir: None,
            #[cfg(any(test, feature = "sim-harness"))]
            sim_activated_external_app_sessions: Vec::new(),
            #[cfg(any(test, feature = "sim-harness"))]
            sim_sidebar_render_count: 0,
            speak_installed: {
                let home = std::env::var("HOME").ok().map(PathBuf::from);
                let current_exe = std::env::current_exe().ok();
                detect_owo_speak_installed(
                    home.as_deref(),
                    current_exe.as_deref(),
                    bridges_config.speak_socket_path.as_deref(),
                )
            },
            addons_state: {
                let home = std::env::var("HOME").ok().map(PathBuf::from);
                let current_exe = std::env::current_exe().ok();
                let mut state = AddonLifecycleState::default();
                state.refresh_installed_statuses(
                    home.as_deref(),
                    current_exe.as_deref(),
                    bridges_config.speak_socket_path.as_deref(),
                );
                state
            },
            addon_lifecycle_tasks: [None, None, None, None],
            bridges_config,
            transcripts_panel: TranscriptsPanelState::default(),
            speak_fetch_task: None,
            speak_fetch_in_flight: false,
            speak_last_fingerprint: None,
            speak_last_fingerprint_check_ms: None,
            speak_last_full_poll_ms: None,
            speak_last_install_probe_ms: Some(0),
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
            #[cfg(any(test, feature = "sim-harness"))]
            debug_sim_remote_latency_ms: None,
        };
        shell.lid_sleep.marker = shell
            .settings_path
            .as_deref()
            .and_then(Path::parent)
            .map(|dir| dir.join(LID_SLEEP_MARKER_FILE_NAME));
        shell.recover_stale_lid_sleep_marker(cx);
        shell.status_line_offer.dir = shell
            .settings_path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        if shell.keep_alive.is_enabled() {
            shell.sync_keep_alive_power_observer();
            shell.trigger_keep_alive_environment_probe(cx);
        }
        let startup_ms = shell.elapsed_ms();
        shell.sync_last_error_toast(startup_ms);
        shell.sync_terminal_bridge(startup_ms);
        shell.sync_status_bar_usage_poll_task(cx);
        shell.sync_center_stage_to_active_session(cx);
        shell.sync_system_monitor_poll_lifecycle(cx);
        if shell.should_probe_speak_bridge() {
            shell.refresh_speak_transcripts_inner(false, false, cx);
        }
        shell.reschedule_deadline_timer(cx);
        shell.pty_wakeup_signal.signal();
        shell.refresh_tickets(cx);
        shell
    }
}
