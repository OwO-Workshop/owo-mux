//! GPUI desktop shell and real macOS adapters for OwO Mux (`owo-mux`).

pub mod agent_shim;
pub mod agent_sprites;
pub(crate) mod app_adapters;
pub mod artifact_server;
pub mod artifact_snapshot;
pub mod buddy_sprites;
mod clipboard_writer;
mod cockpit_shell;
pub mod control_socket;
pub mod file_drop;
pub mod file_index;
mod gh_tickets;
mod ghostty_backend;
mod hang_detector;
mod lid_sleep;
mod local_pty;
pub mod macos_capture;
mod macos_power;
pub mod macos_qos;
pub mod macos_window;
mod mouse_coalesce;
mod panels;
mod persistence_worker;
mod predictive_echo;
pub mod remote_artifact;
mod remote_tmux;
mod sidebar_rename;
#[cfg(any(test, feature = "sim-harness"))]
pub mod sim_fixture;
#[cfg(any(test, feature = "sim-harness"))]
pub mod smoke_checks;
pub mod standard_pack;
pub mod system_metrics;
mod terminal_bridge;
mod terminal_canvas;
mod theme;
pub mod wakeup;
mod worktree_dispatch;

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    AnyWindowHandle, App, Application, Bounds, Context, Entity, KeyBinding, Menu, MenuItem, Render,
    SystemMenuType, TitlebarOptions, WeakEntity, Window, WindowBounds, WindowHandle, WindowOptions,
    actions, prelude::*, px, size,
};
use owo_mux_core::{
    AppSettings, BuddyStateController, CockpitRuntime, CoreError, PanelSlot, SessionBackend,
    TerminalBackend, ThemeColors, ThemePreset,
};

pub use cockpit_shell::CockpitShell;
#[cfg(any(test, feature = "sim-harness"))]
pub use cockpit_shell::SimArtifactPreviewState;
pub use gh_tickets::{
    CommandOutput, GhCommandRunner, GhTicketSource, SystemGhRunner, load_tickets_config,
    load_tickets_config_from_path, load_tickets_config_from_paths, parse_gh_issue_json,
    parse_gh_issues_json,
};
pub use ghostty_backend::{GhosttyTerminalBackend, run_ghostty_debug_benchmark_suite};
pub use local_pty::{DEFAULT_TERM_PROGRAM, LocalPtySessionBackend};
pub use macos_power::{
    MacOsPowerAssertion, MacOsPowerEnvironmentObserver, probe_macos_power_environment,
};
pub use macos_qos::{
    QosQueueTask, ScopedThreadQos, ThreadQosClass, apply_thread_qos, current_thread_qos,
    set_current_thread_qos, spawn_on_qos_queue,
};
pub use remote_tmux::{
    AdaptiveLivenessPollBackoff, DiscoveredRemotePane, LocalSessionBackend, LocalTmuxTransport,
    MultiHostSessionBackend, RemoteConnectionStatus, RemoteTmuxOptions, RemoteTmuxSessionBackend,
    TmuxTransport, TmuxTransportConnection, parse_tmux_version, probe_local_tmux_binary_from,
};
pub use sidebar_rename::{
    InlineRenameOutcome, InlineSessionRename, InlineSidebarRename, InlineSidebarRenameOutcome,
    MAX_FOLDER_NAME_CHARS, MAX_SESSION_TITLE_CHARS, SidebarRenameTarget,
};
#[cfg(any(test, feature = "sim-harness"))]
pub use sim_fixture::{
    DEFAULT_SIM_AMBIENT_PHASE_MS, DEFAULT_SIM_EPOCH_SECS, DEFAULT_SIM_NOW_MS, SIM_TICKET_REPO_NAME,
    SIM_TICKET_REPO_OWNER, SimFixture, SimFolderSeed, SimRemoteHostSeed, SimSessionSeed,
    SimTempArtifactDir,
};
pub use wakeup::{WakeupReceiver, WakeupSignal, wakeup_channel};
pub use worktree_dispatch::{
    DispatchSpawnCommand, LEGACY_SETUP_HOOK_DEPRECATION_WARNING, PreparedWorktree,
    build_dispatch_spawn_command, build_remote_git_probe_command, build_remote_git_probe_ssh_args,
    build_remote_worktree_script, classify_remote_git_probe_output, decode_working_directory_path,
    discover_git_repo_from_dir, discover_remote_git_repo_from_dir, prepare_worktree_for_host,
    resolve_worktree_setup_hook, shell_single_quote,
};

actions!(
    owo_mux,
    [
        QuitApp,
        ResetLayout,
        OpenSettings,
        ToggleCommandPalette,
        ToggleTicketsKanban,
        ToggleSystemMonitor
    ]
);

/// UI-visible display name shown in window titles, macOS app menus, and the Left Sidebar header (`PROG-051`).
pub const APP_DISPLAY_NAME: &str = "OwO Mux";

/// Applies loaded `AppSettings` to `runtime` and `buddies` on startup, returning the resolved `(ThemePreset, ThemeColors)`.
pub fn apply_startup_app_settings<S, T>(
    runtime: &mut CockpitRuntime<S, T>,
    buddies: &mut BuddyStateController,
    settings: &AppSettings,
) -> Result<(ThemePreset, ThemeColors), CoreError>
where
    S: SessionBackend,
    T: TerminalBackend,
{
    buddies.set_active_pack(settings.icon_pack);
    runtime.set_panel_visible(PanelSlot::BuddiesSliver, settings.show_inline_buddies)?;
    runtime.set_panel_visible(PanelSlot::Sidebar, true)?;
    let theme_colors = ThemeColors::resolve(settings.theme_preset, settings.attention_color);
    runtime.apply_terminal_config(settings.terminal.to_vt_config(&theme_colors));
    runtime.set_option_as_alt(settings.terminal.macos_option_as_alt);
    runtime.set_debug_mode(settings.debug_mode);
    Ok((settings.theme_preset, theme_colors))
}

/// Builds the canonical macOS application menu bar for OwO Mux.
pub fn build_app_menus() -> Vec<Menu> {
    vec![Menu {
        name: APP_DISPLAY_NAME.into(),
        items: vec![
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::action("Command Palette…", ToggleCommandPalette),
            MenuItem::action("Tickets Kanban Board", ToggleTicketsKanban),
            MenuItem::action("System Monitor", ToggleSystemMonitor),
            MenuItem::action("Reset Panel Layout", ResetLayout),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action(format!("Quit {APP_DISPLAY_NAME}"), QuitApp),
        ],
    }]
}

/// Runtime launch options controlling the desktop app's `0o600` Unix control socket.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    /// Explicitly opts into `orchestrate` MCP tools on the desktop app's control socket.
    pub allow_orchestrate: bool,
    /// Optional override for the control Unix domain socket path.
    pub socket_path: Option<PathBuf>,
}

/// Schedules a deferred `window_handle.update` from a global `cx.on_action` callback so GPUI 0.2.2
/// can restore the active window after `App::update_window_id`'s `take()` before the handler runs.
pub fn defer_window_action_update<V, F>(
    window_handle: WindowHandle<V>,
    action_name: &'static str,
    cx: &mut App,
    update: F,
) where
    V: Render + 'static,
    F: FnOnce(&mut V, &mut Window, &mut Context<V>) + 'static,
{
    cx.defer(move |cx| {
        let main_handle = AnyWindowHandle::from(window_handle);
        if let Err(err) = window_handle.update(cx, update)
            && cx.windows().contains(&main_handle)
        {
            eprintln!("owo-mux menu action {action_name} failed: {err}");
        }
    });
}

/// Launches the native macOS GPUI OwO Mux desktop window with default options.
pub fn launch_app() {
    launch_app_with_options(LaunchOptions::default());
}

/// Launches the native macOS GPUI OwO Mux desktop window with explicit `LaunchOptions`.
///
/// Binds global menu actions (`Cmd+,`, `Cmd+Q`, `Cmd+K`, `Cmd+M` / `Cmd+Shift+K`, `Cmd+S`, `Cmd+Shift+0`), opens a centered
/// `CockpitShell` window, hooks
/// `sessions.json` persistence, `tmux -C` client detach, remote artifact cache cleanup, and
/// `control.sock` cleanup on app quit, and exits if window creation fails.
pub fn launch_app_with_options(options: LaunchOptions) {
    agent_shim::install_local_agent_shims();
    Application::new().run(move |cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("cmd-,", OpenSettings, None),
            KeyBinding::new("cmd-q", QuitApp, None),
            KeyBinding::new("cmd-k", ToggleCommandPalette, None),
            KeyBinding::new("cmd-m", ToggleTicketsKanban, None),
            KeyBinding::new("cmd-shift-k", ToggleTicketsKanban, None),
            KeyBinding::new("cmd-s", ToggleSystemMonitor, None),
            KeyBinding::new("cmd-shift-0", ResetLayout, None),
        ]);
        cx.on_action(|_: &QuitApp, cx| cx.quit());
        cx.set_menus(build_app_menus());

        let bounds = Bounds::centered(
            None,
            size(
                px(theme::DEFAULT_WINDOW_WIDTH_PX),
                px(theme::DEFAULT_WINDOW_HEIGHT_PX),
            ),
            cx,
        );

        let mut cockpit_entity: Option<Entity<CockpitShell>> = None;
        let open_result = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(APP_DISPLAY_NAME.into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| {
                cx.activate(true);
                let entity =
                    cx.new(|cx| CockpitShell::new_with_options(options.clone(), window, cx));
                cockpit_entity = Some(entity.clone());
                entity
            },
        );

        match open_result {
            Ok(window_handle) => {
                let cockpit_weak: Option<WeakEntity<CockpitShell>> =
                    cockpit_entity.take().map(|entity| entity.downgrade());
                cx.on_action(move |_: &OpenSettings, cx| {
                    defer_window_action_update(
                        window_handle,
                        "OpenSettings",
                        cx,
                        |shell, window, cx| {
                            shell.open_mux_settings(Some(window), cx);
                        },
                    );
                });
                let quitting = Rc::new(Cell::new(false));
                cx.on_window_closed(move |cx| {
                    let main_handle: AnyWindowHandle = window_handle.into();
                    if !cx.windows().contains(&main_handle) && !quitting.replace(true) {
                        cx.quit();
                    }
                })
                .detach();
                // App-level fallback ensures Reset Layout fires even if focus is unset.
                cx.on_action(move |_: &ResetLayout, cx| {
                    defer_window_action_update(
                        window_handle,
                        "ResetLayout",
                        cx,
                        |shell, window, cx| {
                            if !shell.has_open_modal_overlay() {
                                shell.reset_panel_layout(window, cx);
                            }
                        },
                    );
                });
                cx.on_action(move |_: &ToggleCommandPalette, cx| {
                    defer_window_action_update(
                        window_handle,
                        "ToggleCommandPalette",
                        cx,
                        |shell, window, cx| {
                            shell.toggle_command_palette(window, cx);
                        },
                    );
                });
                cx.on_action(move |_: &ToggleTicketsKanban, cx| {
                    defer_window_action_update(
                        window_handle,
                        "ToggleTicketsKanban",
                        cx,
                        |shell, window, cx| {
                            shell.toggle_tickets_kanban(window, cx);
                        },
                    );
                });
                cx.on_action(move |_: &ToggleSystemMonitor, cx| {
                    defer_window_action_update(
                        window_handle,
                        "ToggleSystemMonitor",
                        cx,
                        |shell, window, cx| {
                            shell.toggle_system_monitor(window, cx);
                        },
                    );
                });
                // Persist sessions, detach tmux clients, and unlink control.sock before `[NSApp terminate:]` bypasses Rust `Drop` on Cmd+Q.
                cx.on_app_quit(move |cx| {
                    let flushed_via_window = window_handle
                        .update(cx, |shell, _window, _cx| {
                            shell.persist_sessions_on_quit();
                            shell.shutdown_center_webview();
                            shell.shutdown_sessions();
                            shell.shutdown_control_socket();
                            shell.shutdown_keep_alive();
                            shell.cleanup_remote_artifact_cache();
                        })
                        .is_ok();
                    if !flushed_via_window
                        && let Some(cockpit) = cockpit_weak.as_ref().and_then(WeakEntity::upgrade)
                    {
                        cockpit.update(cx, |shell, _cx| {
                            shell.persist_sessions_on_quit();
                            shell.shutdown_center_webview();
                            shell.shutdown_sessions();
                            shell.shutdown_control_socket();
                            shell.shutdown_keep_alive();
                            shell.cleanup_remote_artifact_cache();
                        });
                    }
                    async {}
                })
                .detach();
            }
            Err(err) => {
                eprintln!("owo-mux failed to open GPUI window: {err}");
                cx.quit();
            }
        }
    });
}
