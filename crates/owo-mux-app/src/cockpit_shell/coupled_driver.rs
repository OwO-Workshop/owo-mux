use std::path::{Path, PathBuf};

use owo_mux_core::{
    AgentRegistry, BuddyIconId, BuddyPose, CoreError, CoupledDriverContext, CoupledSurfaceKind,
    Host, HostKind, MuxBuiltInSurface, OpenSuiteOutcome, OwoSuitesConfig, Session, SessionId,
    StandardBuddy, build_coupled_driver_spawn_spec, load_suites_config_from_config_dir,
};

use super::sessions::{
    DEFAULT_AGY_HELPER_MODEL, DEFAULT_HELPER_EFFORT, build_helper_owo_mcp_config_json,
};
use super::status_bar::apply_local_harness_status_line;
use super::*;

/// Loads merged built-in and `[suites.<slug>]` definitions from `~/.config/owo/owo.toml` (`#698`).
pub(super) fn load_active_suites_config() -> OwoSuitesConfig {
    default_owo_config_dir()
        .map(|dir| {
            let (cfg, err) = load_suites_config_from_config_dir(&dir);
            if let Some(err) = err {
                eprintln!("owo-mux suites config warning: {err}");
            }
            cfg
        })
        .unwrap_or_default()
}

/// Resolves the Coupled Driver agent profile and optional `--model` override.
/// Canonical `[defaults]` from `owo.toml` take precedence over `[dispatch]` helper settings,
/// while avoiding inheriting `[dispatch].helper_model` when `default_coding_agent` selects a
/// different agent than `[dispatch].helper_agent`.
pub(super) fn resolve_coupled_driver_agent_and_model<'a>(
    shared_defaults: &'a OwoSharedDefaultsConfig,
    tickets_config: &'a TicketsConfig,
    fallback_agent: &str,
) -> (String, Option<&'a str>) {
    let agent_id = shared_defaults
        .default_coding_agent
        .clone()
        .or_else(|| tickets_config.helper_agent.clone())
        .unwrap_or_else(|| fallback_agent.to_string());
    let model_override = shared_defaults.default_model.as_deref().or_else(|| {
        let uses_different_shared_agent = shared_defaults
            .default_coding_agent
            .as_deref()
            .is_some_and(|default_agent| {
                tickets_config
                    .helper_agent
                    .as_deref()
                    .is_none_or(|helper| !helper.eq_ignore_ascii_case(default_agent))
            });
        if uses_different_shared_agent {
            None
        } else {
            tickets_config.helper_model.as_deref()
        }
    });
    (agent_id, model_override)
}

/// Resolves the local spawn command for a 1:1 session-scoped Coupled Agent PTY, using canonical
/// `[defaults]` (`default_coding_agent`, `default_model`) from `owo.toml` and passing the
/// surface-specific `context_prompt` and resolved `working_directory`.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_coupled_driver_spawn_command(
    agents: &AgentRegistry,
    profile_id: &str,
    model_override: Option<&str>,
    effort_override: Option<&str>,
    owo_cli_binary: Option<&Path>,
    dangerously_skip_permissions: bool,
    host: &Host,
    login_shell: &str,
    context_prompt: &str,
    working_directory: &str,
) -> (Option<String>, DispatchSpawnCommand) {
    let Some(profile) = agents.resolve_profile(profile_id) else {
        return (
            None,
            DispatchSpawnCommand {
                program: None,
                args: Vec::new(),
                working_directory: Some(working_directory.to_string()),
            },
        );
    };
    if profile.id.eq_ignore_ascii_case("zsh") {
        return (
            Some(profile.id.clone()),
            DispatchSpawnCommand {
                program: None,
                args: Vec::new(),
                working_directory: Some(working_directory.to_string()),
            },
        );
    }
    let resolved_model = model_override.or_else(|| {
        profile
            .id
            .eq_ignore_ascii_case("agy")
            .then_some(DEFAULT_AGY_HELPER_MODEL)
    });
    let resolved_effort = effort_override.or_else(|| {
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
        if profile
            .prompt_args
            .first()
            .is_some_and(|arg| !arg.replace("{prompt}", context_prompt).starts_with('-'))
        {
            prompt_args.push("--".to_string());
        }
    }
    prompt_args.extend(
        profile
            .prompt_args
            .iter()
            .map(|arg| arg.replace("{prompt}", context_prompt)),
    );
    let args =
        agents.apply_skip_permissions_flag(&profile.id, prompt_args, dangerously_skip_permissions);
    let args = if matches!(host.kind, HostKind::Local) {
        let args = apply_local_harness_status_line(agents, &profile.id, args, None);
        apply_local_session_id(agents, &profile.id, args)
    } else {
        args
    };
    let spawn = build_agent_spawn_command(
        &profile.command,
        &args,
        Some(working_directory.to_string()),
        host,
        login_shell,
    );
    (Some(profile.id.clone()), spawn)
}

/// Resolves the user-facing coupled surface title, normalizing the built-in Manage surface (`#723`).
pub(super) fn resolve_coupled_session_display_title(session: Option<&Session>) -> String {
    let Some(session) = session else {
        return "Browser".to_string();
    };
    if session.built_in_webview == Some(MuxBuiltInSurface::SessionTracker) {
        return "Manage".to_string();
    }
    let normalized = CoupledBrowserDriverProps::normalize_surface_title(&session.title);
    if normalized.is_empty() {
        "Browser".to_string()
    } else {
        normalized.to_string()
    }
}

impl CockpitShell {
    /// Builds Brass+Brass Coupled Browser Driver props when a Unified Browser (`WKWebView`) session is active.
    pub(super) fn active_coupled_browser_driver_props(&self) -> Option<CoupledBrowserDriverProps> {
        if self.center_webview.is_terminal() {
            return None;
        }
        let controller = self.runtime.controller();
        let active_session = controller
            .active_session_id()
            .and_then(|id| controller.session(id));
        let session_title = resolve_coupled_session_display_title(active_session);
        let driver_label = self
            .shared_defaults
            .default_coding_agent
            .clone()
            .or_else(|| self.tickets.config.helper_agent.clone())
            .unwrap_or_else(|| self.tickets.resolved_default_agent());
        let projected_buddy = active_session.and_then(|session| {
            self.buddies
                .controller
                .project_buddies(controller, self.elapsed_ms())
                .into_iter()
                .find(|view| view.session_id == session.id)
        });
        let (buddy_icon, buddy_pose, buddy_frame_index, custom_sprite) = match projected_buddy {
            Some(view) => (view.icon, view.pose, view.frame_index, view.custom_sprite),
            None => (
                BuddyIconId::OwOStandard(StandardBuddy::Spark),
                BuddyPose::Typing,
                0,
                None,
            ),
        };
        Some(CoupledBrowserDriverProps {
            session_title,
            driver_label,
            buddy_icon,
            buddy_pose,
            buddy_frame_index,
            custom_sprite,
        })
    }

    /// Resolves the live `control.sock` path exposed to coupled Agent PTYs via `OWO_MUX_CONTROL_SOCK`.
    fn coupled_driver_control_socket_path(&self) -> Option<String> {
        self._control_listener
            .as_ref()
            .map(|listener| listener.socket_path().to_string_lossy().into_owned())
            .or_else(|| {
                std::env::var(control_socket::SOCKET_PATH_ENV)
                    .ok()
                    .filter(|path| !path.trim().is_empty())
            })
            .or_else(|| {
                McpConfig::default()
                    .resolve_socket_path(None)
                    .ok()
                    .map(|path| path.to_string_lossy().into_owned())
            })
    }

    /// Builds `CoupledDriverContext` for `session_id` when it is a Browser or OwO Product session.
    pub(super) fn coupled_driver_context_for_session(
        &self,
        session_id: SessionId,
    ) -> Option<CoupledDriverContext> {
        let controller = self.runtime.controller();
        let session = controller.session(session_id)?;
        let (surface, url) = if let Some(target) = &session.webview {
            (
                CoupledSurfaceKind::from_owo_ui_surface(target.surface),
                target.uri(),
            )
        } else if let Some(built_in) = session.built_in_webview {
            (
                CoupledSurfaceKind::from_built_in_surface(built_in),
                built_in.uri(),
            )
        } else if controller.active_session_id() == Some(session_id)
            && !self.center_webview.is_terminal()
        {
            if let Some(artifact_path) = self.center_webview.active_view().artifact_path() {
                let url = self
                    .center_webview
                    .active_browser_url()
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("owo-artifact://local/{}", artifact_path.display()));
                (CoupledSurfaceKind::Artifact, url)
            } else {
                let url = self.center_webview.active_browser_url()?;
                (CoupledSurfaceKind::from_url(url), url.to_string())
            }
        } else {
            return None;
        };

        Some(CoupledDriverContext {
            session_id,
            surface,
            url,
            control_socket_path: self.coupled_driver_control_socket_path(),
            session_title: resolve_coupled_session_display_title(Some(session)),
            session_cwd: session.working_directory.clone(),
            product_workspace: None,
        })
    }

    /// Spawns and binds a dedicated 1:1 coupled Agent PTY for `parent_session_id` without stealing center-stage focus.
    pub(super) fn spawn_coupled_driver_for_session(
        &mut self,
        parent_session_id: SessionId,
        cx: &mut Context<Self>,
    ) -> Result<SessionId, CoreError> {
        let context = self
            .coupled_driver_context_for_session(parent_session_id)
            .ok_or(CoreError::UnknownSession(parent_session_id))?;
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

        let home_dir = std::env::var_os("HOME")
            .filter(|raw| !raw.is_empty())
            .map(PathBuf::from);
        let spec = build_coupled_driver_spawn_spec(&context, home_dir.as_deref());
        let _ = std::fs::create_dir_all(&spec.working_directory);

        let fallback_agent = self.tickets.resolved_default_agent();
        let (agent_id, model_override) = resolve_coupled_driver_agent_and_model(
            &self.shared_defaults,
            &self.tickets.config,
            &fallback_agent,
        );
        let login_shell = LocalPtySessionBackend::default_login_shell();
        let owo_cli_binary = resolve_owo_cli_binary();
        let (profile_id, spawn_command) = resolve_coupled_driver_spawn_command(
            &self.tickets.config.agents,
            &agent_id,
            model_override,
            self.tickets.config.helper_effort.as_deref(),
            owo_cli_binary.as_deref(),
            self.app_settings.dangerously_skip_permissions,
            &local_host,
            &login_shell,
            &spec.context_prompt,
            &spec.working_directory,
        );

        let previous_active = self.runtime.controller().active_session_id();
        let driver_id = self.runtime.spawn_session_with_env(
            &local_host_id,
            spec.title.clone(),
            spawn_command.program,
            spawn_command.args,
            spawn_command.working_directory,
            spec.env,
        )?;
        let displaced = self
            .runtime
            .bind_coupled_driver(parent_session_id, driver_id)?;
        if let Some(old_driver_id) = displaced
            && let Err(err) = self.runtime.close_session(old_driver_id)
        {
            eprintln!("owo-mux failed to close displaced coupled driver {old_driver_id}: {err}");
        }
        if let Err(err) = self.runtime.rename_session(driver_id, spec.title) {
            eprintln!("owo-mux failed to lock coupled driver title: {err}");
        }
        if let Some(canonical_profile_id) = profile_id
            && let Err(err) = self
                .runtime
                .set_session_agent_profile(driver_id, Some(canonical_profile_id))
        {
            eprintln!("owo-mux failed to record agent profile for coupled driver: {err}");
        }
        if let Some(prev_id) = previous_active
            && prev_id != driver_id
            && self.runtime.controller().session(prev_id).is_some()
        {
            if let Err(err) = self.runtime.focus_session(prev_id) {
                eprintln!(
                    "owo-mux failed to preserve center-stage session after coupled driver spawn: {err}"
                );
            }
        } else if self.runtime.controller().active_session_id() == Some(driver_id) {
            self.runtime.clear_active_session();
        }
        self.helper_terminal_pane.update(cx, |pane, _| {
            pane.reset_for_session_change();
            pane.selection.clear();
        });
        self.sync_helper_session_ids();
        self.persist_sessions_now();
        Ok(driver_id)
    }

    /// Opens or focuses a multi-tool workspace suite inside one named sidebar folder (`#698`).
    pub(super) fn open_suite_inner(
        &mut self,
        suite_slug: &str,
        workspace_override: Option<String>,
        folder_name_override: Option<String>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<OpenSuiteOutcome, CoreError> {
        let suites_config = load_active_suites_config();
        let Some(definition) = suites_config.resolve(suite_slug).cloned() else {
            return Err(CoreError::InvalidConfig {
                key: "suite".to_string(),
                message: format!("unknown suite `{suite_slug}`"),
            });
        };
        let resolved_workspace = workspace_override
            .filter(|dir| !dir.trim().is_empty())
            .or_else(|| definition.workspace.clone())
            .or_else(|| {
                let controller = self.runtime.controller();
                controller
                    .active_session_id()
                    .and_then(|id| controller.session(id))
                    .and_then(|session| session.working_directory.clone())
            });

        self.runtime.set_timestamp_ms(self.elapsed_ms());
        let outcome =
            self.runtime
                .open_suite(&definition, resolved_workspace, folder_name_override)?;
        self.finish_session_focus_change(true, window, false, cx);
        self.sync_coupled_agent_driver_for_browser_session(cx);
        self.persist_sessions_now();
        self.notify_panels(
            PanelDirtyMask::SIDEBAR
                .union(PanelDirtyMask::TERMINAL)
                .union(PanelDirtyMask::RIGHT_DRAWER)
                .union(PanelDirtyMask::SHELL_CHROME),
            cx,
        );
        cx.notify();
        Ok(outcome)
    }

    /// Ensures `parent_session_id` has a live coupled Agent PTY or binds to its folder's existing
    /// Driver Terminal, spawning a dedicated 1:1 coupled driver only when absent (`#698`, `#699`).
    pub(super) fn ensure_coupled_driver_for_session(
        &mut self,
        parent_session_id: SessionId,
        cx: &mut Context<Self>,
    ) -> Option<SessionId> {
        if let Some(existing) = self
            .runtime
            .controller()
            .coupled_driver_session_id(parent_session_id)
        {
            return Some(existing);
        }
        if let Some(folder_driver) = self
            .runtime
            .controller()
            .folder_driver_terminal_session_id(parent_session_id)
        {
            return Some(folder_driver);
        }
        match self.spawn_coupled_driver_for_session(parent_session_id, cx) {
            Ok(driver_id) => {
                self.last_error = None;
                Some(driver_id)
            }
            Err(err) => {
                self.set_last_error("cockpit.coupled_driver", err.to_string());
                cx.notify();
                None
            }
        }
    }

    /// Synchronizes the right-column Coupled Agent Terminal when switching between sessions,
    /// honoring `defaults.lazy_start_coupled_driver` (default `true`, `#698`) so opening a Browser
    /// session or multi-tool suite never eagerly spawns idle agent processes.
    pub(super) fn sync_coupled_agent_driver_for_browser_session(&mut self, cx: &mut Context<Self>) {
        let active_id = self.runtime.controller().active_session_id();
        let is_browser = !self.center_webview.is_terminal()
            || active_id
                .and_then(|id| self.runtime.controller().session(id))
                .is_some_and(|session| session.is_browser_session());
        if is_browser && !self.shared_defaults.lazy_start_coupled_driver {
            if let Some(parent_id) = active_id
                && self.coupled_driver_context_for_session(parent_id).is_some()
            {
                let _ = self.ensure_coupled_driver_for_session(parent_id, cx);
            } else if self.runtime.controller().active_right_drawer_tab().is_some()
                && self.runtime.controller().global_helper_session_id().is_none()
            {
                let _ = self.ensure_docked_helper_session_inner(None, cx);
            }
        }
        self.helper_terminal_pane.update(cx, |pane, _| {
            pane.reset_for_session_change();
        });
        self.sync_terminal_drop_bridge_acceptance(cx);
        if self.runtime.controller().active_right_drawer_tab().is_some() {
            self.notify_panels(PanelDirtyMask::RIGHT_DRAWER, cx);
        }
    }

    /// Restarts the active session's dedicated coupled Agent PTY when a Browser/Product session is
    /// active, or restarts the global OwO Helper when a Terminal session is active.
    pub(super) fn restart_coupled_or_global_helper_session_inner(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Option<SessionId> {
        if let Some(parent_id) = self.runtime.controller().active_session_id()
            && self.coupled_driver_context_for_session(parent_id).is_some()
        {
            if let Some(old_driver_id) = self.runtime.unbind_coupled_driver(parent_id)
                && let Err(err) = self.close_session_inner(old_driver_id, None, false, cx)
            {
                eprintln!("owo-mux failed to close previous coupled driver session: {err}");
            }
            self.helper_terminal_pane.update(cx, |pane, _| {
                pane.reset_for_session_change();
                pane.selection.clear();
            });
            let new_driver_id = match self.spawn_coupled_driver_for_session(parent_id, cx) {
                Ok(driver_id) => {
                    self.last_error = None;
                    Some(driver_id)
                }
                Err(err) => {
                    self.set_last_error("cockpit.coupled_driver", err.to_string());
                    cx.notify();
                    None
                }
            };
            if let Some(win) = window {
                self.focus_docked_helper_pane(win, cx);
            }
            self.sync_terminal_drop_bridge_acceptance(cx);
            self.notify_panels(
                PanelDirtyMask::RIGHT_DRAWER
                    .union(PanelDirtyMask::TERMINAL)
                    .union(PanelDirtyMask::SIDEBAR),
                cx,
            );
            return new_driver_id;
        }
        let existing_global_helpers: Vec<SessionId> = self
            .runtime
            .controller()
            .sessions()
            .iter()
            .filter(|session| {
                session.is_helper
                    && !self
                        .runtime
                        .controller()
                        .is_coupled_driver_session(session.id)
            })
            .map(|session| session.id)
            .collect();
        for helper_id in existing_global_helpers {
            if let Err(err) = self.close_session_inner(helper_id, None, false, cx) {
                eprintln!("owo-mux failed to close previous OwO Helper session: {err}");
            }
        }
        self.helper_terminal_pane.update(cx, |pane, _| {
            pane.reset_for_session_change();
            pane.selection.clear();
        });
        self.ensure_docked_helper_session_inner(window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coupled_driver_spawn_command_uses_canonical_defaults_and_injects_context_prompt() {
        let agents = AgentRegistry::builtin_ref();
        let host = Host {
            id: HostId::new("local"),
            label: "Local".to_string(),
            kind: HostKind::Local,
            is_lid_safe: true,
        };
        let prompt = "You are the dedicated OwO Mux Coupled Agent Driver for session 42 (OwO Pixel)";
        let (profile_id, spawn) = resolve_coupled_driver_spawn_command(
            agents,
            "claude",
            Some("claude-sonnet-4-6"),
            Some("low"),
            None,
            false,
            &host,
            "/bin/zsh",
            prompt,
            "/Users/tester/.owo/sessions/42",
        );
        assert_eq!(profile_id.as_deref(), Some("claude"));
        assert_eq!(
            spawn.working_directory.as_deref(),
            Some("/Users/tester/.owo/sessions/42")
        );
        let joined_args = spawn.args.join(" ");
        assert!(
            joined_args.contains("claude-sonnet-4-6"),
            "expected canonical default_model in spawn args, got {joined_args:?}"
        );
        assert!(
            joined_args.contains("Coupled Agent Driver for session 42"),
            "expected coupled context prompt in spawn args, got {joined_args:?}"
        );
    }

    #[test]
    fn coupled_driver_does_not_leak_helper_model_onto_different_shared_default_agent() {
        let shared = OwoSharedDefaultsConfig {
            default_coding_agent: Some("claude".to_string()),
            default_model: None,
            ..OwoSharedDefaultsConfig::default()
        };
        let mut tickets = TicketsConfig::default();
        tickets.helper_agent = Some("agy".to_string());
        tickets.helper_model = Some("gemini-4-neon-low".to_string());
        let (agent, model) = resolve_coupled_driver_agent_and_model(&shared, &tickets, "claude");
        assert_eq!(agent, "claude");
        assert_eq!(model, None);
    }

    #[test]
    fn coupled_driver_spawn_command_zsh_fallback_preserves_working_directory() {
        let agents = AgentRegistry::builtin_ref();
        let host = Host {
            id: HostId::new("local"),
            label: "Local".to_string(),
            kind: HostKind::Local,
            is_lid_safe: true,
        };
        let (profile_id, spawn) = resolve_coupled_driver_spawn_command(
            agents,
            "zsh",
            None,
            None,
            None,
            false,
            &host,
            "/bin/zsh",
            "unused",
            "/Users/tester/.owo/sessions/99",
        );
        assert_eq!(profile_id.as_deref(), Some("zsh"));
        assert_eq!(spawn.program, None);
        assert!(spawn.args.is_empty());
        assert_eq!(
            spawn.working_directory.as_deref(),
            Some("/Users/tester/.owo/sessions/99")
        );
    }

    #[test]
    fn quick_open_launcher_menu_includes_terminal_browser_suites_and_all_ten_tools() {
        let controller = CockpitController::new(Host {
            id: HostId::new("local"),
            label: "Local".to_string(),
            kind: HostKind::Local,
            is_lid_safe: true,
        });
        let entries = super::super::sidebar::build_sidebar_context_menu_entries(
            &SidebarContextMenuTarget::QuickOpenLauncher,
            &controller,
            AgentRegistry::builtin_ref(),
            "claude",
            &HashSet::new(),
        );
        let labels: Vec<&str> = entries
            .iter()
            .filter_map(|entry| match entry {
                super::super::sidebar::SidebarContextMenuEntry::Action { label, .. } => {
                    Some(label.as_str())
                }
                super::super::sidebar::SidebarContextMenuEntry::Divider => None,
            })
            .collect();
        assert!(labels.contains(&"New Terminal (⌘N)"));
        assert!(labels.contains(&"New Browser"));
        assert!(labels.contains(&"Launch Suite: Game Studio"));
        assert!(labels.contains(&"Launch Suite: Hardware Lab"));
        assert!(labels.contains(&"Launch Suite: Print Station"));
        for tool in owo_mux_core::OWO_QUICK_OPEN_TOOLS {
            let expected = format!("Open {}", tool.label);
            assert!(
                labels.iter().any(|label| *label == expected),
                "missing `{expected}` in + Quick-Open launcher picker"
            );
        }
    }

    #[test]
    fn coupled_session_display_title_maps_manage_surface_and_legacy_tracker_name()
    -> Result<(), CoreError> {
        assert_eq!(resolve_coupled_session_display_title(None), "Browser");

        let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let (manage_id, _) = controller.open_built_in_webview_session(
            &HostId::new("local"),
            MuxBuiltInSurface::SessionTracker,
        )?;
        let manage_session = controller.session(manage_id);
        assert_eq!(
            resolve_coupled_session_display_title(manage_session),
            "Manage"
        );

        let engine_id =
            controller.create_session(&HostId::new("local"), "OwO Engine".into(), None)?;
        assert_eq!(
            resolve_coupled_session_display_title(controller.session(engine_id)),
            "OwO Engine"
        );
        Ok(())
    }
}
