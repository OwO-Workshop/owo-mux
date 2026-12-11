//! GPUI desktop shell and real macOS adapters for OwO Mux (`owo-mux`).

pub mod agent_shim;
pub mod agent_sprites;
pub(crate) mod app_adapters;
pub mod artifact_server;
pub mod artifact_share;
pub mod artifact_snapshot;
pub mod buddy_sprites;
mod clipboard_writer;
mod cockpit_shell;
pub mod config_watcher;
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
pub mod owod_client;
mod panels;
mod persistence_worker;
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

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    Action, AnyWindowHandle, App, Application, Bounds, Context, Entity, KeyBinding, Menu, MenuItem,
    OsAction, Render, SystemMenuType, TitlebarOptions, WeakEntity, Window, WindowBounds,
    WindowHandle, WindowOptions, actions, prelude::*, px, size,
};
use owo_mux_core::{
    AppSettings, BuddyStateController, CockpitRuntime, CoreError, PanelSlot, SessionBackend,
    TerminalBackend, ThemeColors, ThemePreset, WorkspacePreset,
};

#[cfg(any(test, feature = "sim-harness"))]
pub use cockpit_shell::SimArtifactPreviewState;
pub use cockpit_shell::{CockpitShell, ColdLaunchUrlBuffer};
pub use gh_tickets::{
    CommandOutput, GhCommandRunner, GhTicketSource, SystemGhRunner, load_tickets_config,
    load_tickets_config_from_path, parse_gh_issue_json, parse_gh_issues_json,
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
    DispatchSpawnCommand, PreparedWorktree, build_agent_spawn_command,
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
        ToggleSystemMonitor,
        SaveWorkspacePresetAction,
        OpenManageSessions,
        EditUndo,
        EditRedo,
        EditCut,
        EditCopy,
        EditPaste,
        EditSelectAll,
    ]
);

/// GPUI menu action launching a specific saved workspace preset by slug.
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = owo_mux, no_json)]
pub struct LaunchWorkspacePresetAction {
    /// Validated workspace preset slug from `~/.config/owo/workspaces/<slug>.toml`.
    pub slug: String,
}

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

/// Builds the workspace preset menu items shared by `OwO Mux > Workspaces` and `File > Open Workspace`.
fn build_workspace_menu_items(presets: &[WorkspacePreset]) -> Vec<MenuItem> {
    let mut workspace_items = Vec::with_capacity(presets.len() + 3);
    if !presets.is_empty() {
        for preset in presets {
            workspace_items.push(MenuItem::action(
                preset.label.clone(),
                LaunchWorkspacePresetAction {
                    slug: preset.slug.clone(),
                },
            ));
        }
        workspace_items.push(MenuItem::separator());
    }
    workspace_items.push(MenuItem::action(
        "Save Current Workspace",
        SaveWorkspacePresetAction,
    ));
    workspace_items.push(MenuItem::action(
        "Manage Workspaces & History…",
        OpenManageSessions,
    ));
    workspace_items
}

/// Builds the canonical macOS application menu bar (`OwO Mux | File | Edit`), including the
/// `Workspaces` and `File > Open Workspace` submenus populated from `presets` and the standard
/// `Edit` menu so AppKit's responder chain delivers `cut:`/`copy:`/`paste:`/`selectAll:` to focused
/// `WKWebView`s.
pub fn build_app_menus_with_workspaces(presets: &[WorkspacePreset]) -> Vec<Menu> {
    vec![
        Menu {
            name: APP_DISPLAY_NAME.into(),
            items: vec![
                MenuItem::action("Settings…", OpenSettings),
                MenuItem::separator(),
                MenuItem::action("Command Palette…", ToggleCommandPalette),
                MenuItem::submenu(Menu {
                    name: "Workspaces".into(),
                    items: build_workspace_menu_items(presets),
                }),
                MenuItem::action("Tickets Kanban Board", ToggleTicketsKanban),
                MenuItem::action("System Monitor", ToggleSystemMonitor),
                MenuItem::action("Reset Panel Layout", ResetLayout),
                MenuItem::separator(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action(format!("Quit {APP_DISPLAY_NAME}"), QuitApp),
            ],
        },
        Menu {
            name: "File".into(),
            items: vec![MenuItem::submenu(Menu {
                name: "Open Workspace".into(),
                items: build_workspace_menu_items(presets),
            })],
        },
        Menu {
            name: "Edit".into(),
            items: vec![
                MenuItem::os_action("Undo", EditUndo, OsAction::Undo),
                MenuItem::os_action("Redo", EditRedo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action("Cut", EditCut, OsAction::Cut),
                MenuItem::os_action("Copy", EditCopy, OsAction::Copy),
                MenuItem::os_action("Paste", EditPaste, OsAction::Paste),
                MenuItem::separator(),
                MenuItem::os_action("Select All", EditSelectAll, OsAction::SelectAll),
            ],
        },
    ]
}

/// Builds the canonical macOS application menu bar for OwO Mux with an empty Workspaces list.
pub fn build_app_menus() -> Vec<Menu> {
    build_app_menus_with_workspaces(&[])
}

/// Runtime launch options controlling the desktop app's `0o600` Unix control socket and visibility.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    /// Optional CLI override for `orchestrate` MCP tools (`None` inherits `mcp-policy.toml` / default-open).
    pub allow_orchestrate: Option<bool>,
    /// Launches hidden with `NSApplicationActivationPolicyProhibited` (no Dock icon or focus steal).
    pub headless: bool,
    /// Optional override for the control Unix domain socket path.
    pub socket_path: Option<PathBuf>,
}

/// Registers a global `cx.on_action` fallback that defers `window_handle.update` so GPUI 0.2.2
/// restores the active window after `App::update_window_id`'s `take()` before the handler runs.
pub fn on_window_action<A, V>(
    window_handle: WindowHandle<V>,
    cx: &mut App,
    update: fn(&mut V, &mut Window, &mut Context<V>),
) where
    A: Action,
    V: Render + 'static,
{
    cx.on_action(move |_: &A, cx| {
        cx.defer(move |cx| {
            let main_handle = AnyWindowHandle::from(window_handle);
            if let Err(err) = window_handle.update(cx, update)
                && cx.windows().contains(&main_handle)
            {
                owo_mux_core::log_event(
                    owo_mux_core::LogLevel::Error,
                    "menu.action",
                    None,
                    None,
                    &format!("menu action {} failed: {err}", A::name_for_type()),
                );
            }
        });
    });
}

/// Launches the native macOS GPUI OwO Mux desktop window with default options.
pub fn launch_app() {
    launch_app_with_options(LaunchOptions::default());
}

/// Installs a panic hook that logs `ERROR source=panic` with thread, location, payload, and a compact backtrace before chaining the prior hook.
fn install_panic_log_hook() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let thread_name = std::thread::current()
                .name()
                .unwrap_or("unnamed")
                .to_string();
            let location = info
                .location()
                .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
                .unwrap_or_else(|| "unknown".to_string());
            let payload = info
                .payload()
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
                .unwrap_or("non-string panic payload");
            let bt_raw = std::backtrace::Backtrace::force_capture().to_string();
            let compact_bt: String = bt_raw
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .take(12)
                .collect::<Vec<_>>()
                .join(" | ");
            let message = format!(
                "thread={thread_name} location={location} payload={payload} backtrace={compact_bt}"
            );
            owo_mux_core::log_event(owo_mux_core::LogLevel::Error, "panic", None, None, &message);
            previous(info);
        }));
    });
}

/// Binds the canonical global application keymap (`Cmd+,`, `Cmd+Q`, `Cmd+K` / `Cmd+Shift+P`, `Cmd+Shift+K`, `Cmd+Option+S`, `Cmd+Shift+0`, and scoped `EditMenu` chords).
///
/// `cmd-k` is registered ahead of `cmd-shift-p` for `ToggleCommandPalette` so GPUI picks `⌘K` as the
/// macOS `NSMenuItem` key equivalent and AppKit `performKeyEquivalent:` routes `Cmd+K` even when a `WKWebView` has focus.
pub fn bind_app_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-q", QuitApp, None),
        KeyBinding::new("cmd-k", ToggleCommandPalette, None),
        KeyBinding::new("cmd-shift-p", ToggleCommandPalette, None),
        KeyBinding::new("cmd-shift-k", ToggleTicketsKanban, None),
        KeyBinding::new("cmd-alt-s", ToggleSystemMonitor, None),
        KeyBinding::new("cmd-shift-0", ResetLayout, None),
        // Scoped to an inactive context so GPUI populates NSMenuItem key equivalents (`Cmd+X/C/V/A`)
        // without its own keymap swallowing chords before CockpitShell or AppKit's WKWebView responder chain.
        KeyBinding::new("cmd-x", EditCut, Some("EditMenu")),
        KeyBinding::new("cmd-c", EditCopy, Some("EditMenu")),
        KeyBinding::new("cmd-v", EditPaste, Some("EditMenu")),
        KeyBinding::new("cmd-a", EditSelectAll, Some("EditMenu")),
    ]);
}

/// Launches the native macOS GPUI OwO Mux desktop window with explicit `LaunchOptions`.
///
/// Binds global menu actions (`Cmd+,`, `Cmd+Q`, `Cmd+K`, `Cmd+Shift+K`, `Cmd+Option+S`, `Cmd+Shift+0`), opens a centered
/// `CockpitShell` window, hooks
/// `sessions.json` persistence, `tmux -C` client detach, remote artifact cache cleanup, and
/// `control.sock` cleanup on app quit, and exits if window creation fails.
pub fn launch_app_with_options(options: LaunchOptions) {
    let (logging_cfg, logging_err) = owo_mux_core::default_owo_config_dir()
        .map(|dir| owo_mux_core::load_shared_logging_config_from_config_dir(&dir))
        .unwrap_or_default();
    let _ = owo_mux_core::init_mux_logger(
        logging_cfg.effective_mux_level(),
        logging_cfg.max_file_mb,
        logging_cfg.max_rotated_files,
    );
    install_panic_log_hook();
    if let Some(err) = logging_err {
        owo_mux_core::log_event(
            owo_mux_core::LogLevel::Warn,
            "startup.logging_config",
            None,
            None,
            &format!("failed to parse [logging] in owo.toml; using defaults: {err}"),
        );
    }
    owo_mux_core::log_event(
        owo_mux_core::LogLevel::Info,
        "startup",
        None,
        None,
        &format!(
            "version={} pid={} headless={}",
            env!("CARGO_PKG_VERSION"),
            std::process::id(),
            options.headless
        ),
    );
    agent_shim::install_local_agent_shims();
    let headless = options.headless;
    if headless && let Err(err) = macos_capture::set_headless_activation_policy() {
        owo_mux_core::log_event(
            owo_mux_core::LogLevel::Error,
            "startup.headless_policy",
            None,
            None,
            &format!("failed to set headless activation policy: {err}"),
        );
        return;
    }
    let app = if headless {
        Application::headless()
    } else {
        Application::new()
    };
    let open_url_buffer = Rc::new(RefCell::new(ColdLaunchUrlBuffer::new()));
    {
        let open_url_buffer = Rc::clone(&open_url_buffer);
        app.on_open_urls(move |urls| {
            open_url_buffer.borrow_mut().push_raw_urls(urls);
        });
    }
    app.run(move |cx: &mut App| {
        if let Err(err) = cx.text_system().add_fonts(vec![
            Cow::Borrowed(include_bytes!("../assets/fonts/0xProto-Regular.ttf")),
            Cow::Borrowed(include_bytes!("../assets/fonts/0xProto-Bold.ttf")),
            Cow::Borrowed(include_bytes!("../assets/fonts/0xProto-Italic.ttf")),
        ]) {
            owo_mux_core::log_event(
                owo_mux_core::LogLevel::Warn,
                "startup.fonts",
                None,
                None,
                &format!("failed to register bundled 0xProto fonts: {err}"),
            );
        }
        bind_app_keys(cx);
        cx.on_action(|_: &QuitApp, cx| cx.quit());
        let initial_presets = owo_mux_core::default_workspace_presets_dir()
            .and_then(|dir| owo_mux_core::list_workspace_presets(&dir).ok())
            .unwrap_or_default();
        cx.set_menus(build_app_menus_with_workspaces(&initial_presets));

        let bounds = if headless {
            Bounds {
                origin: gpui::point(px(0.0), px(0.0)),
                size: size(
                    px(theme::DEFAULT_WINDOW_WIDTH_PX),
                    px(theme::DEFAULT_WINDOW_HEIGHT_PX),
                ),
            }
        } else {
            Bounds::centered(
                None,
                size(
                    px(theme::DEFAULT_WINDOW_WIDTH_PX),
                    px(theme::DEFAULT_WINDOW_HEIGHT_PX),
                ),
                cx,
            )
        };

        let mut cockpit_entity: Option<Entity<CockpitShell>> = None;
        let open_result = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(APP_DISPLAY_NAME.into()),
                    ..Default::default()
                }),
                show: !headless,
                focus: !headless,
                ..Default::default()
            },
            |window, cx| {
                if !headless {
                    cx.activate(true);
                }
                let entity =
                    cx.new(|cx| CockpitShell::new_with_options(options.clone(), window, cx));
                cockpit_entity = Some(entity.clone());
                entity
            },
        );

        match open_result {
            Ok(window_handle) => {
                let async_app = cx.to_async();
                open_url_buffer.borrow_mut().attach_sink(move |link| {
                    let async_app = async_app.clone();
                    async_app
                        .spawn(async move |cx| {
                            let _ = cx.update(|cx| {
                                let _ = window_handle.update(cx, |shell, window, cx| {
                                    shell.present_room_join_link(link, Some(window), cx);
                                });
                            });
                        })
                        .detach();
                });
                let cockpit_weak: Option<WeakEntity<CockpitShell>> =
                    cockpit_entity.take().map(|entity| entity.downgrade());
                on_window_action::<OpenSettings, _>(window_handle, cx, |shell, window, cx| {
                    shell.open_mux_settings(Some(window), cx);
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
                on_window_action::<ResetLayout, _>(window_handle, cx, |shell, window, cx| {
                    if !shell.has_open_modal_overlay() {
                        shell.reset_panel_layout(window, cx);
                    }
                });
                on_window_action::<ToggleCommandPalette, _>(
                    window_handle,
                    cx,
                    |shell, window, cx| {
                        shell.toggle_command_palette(window, cx);
                    },
                );
                on_window_action::<ToggleTicketsKanban, _>(
                    window_handle,
                    cx,
                    |shell, window, cx| {
                        shell.toggle_tickets_kanban(window, cx);
                    },
                );
                on_window_action::<ToggleSystemMonitor, _>(
                    window_handle,
                    cx,
                    |shell, window, cx| {
                        shell.toggle_system_monitor(window, cx);
                    },
                );
                cx.on_action(move |action: &LaunchWorkspacePresetAction, cx| {
                    let slug = action.slug.clone();
                    cx.defer(move |cx| {
                        let main_handle = AnyWindowHandle::from(window_handle);
                        if let Err(err) = window_handle.update(cx, |shell, _window, cx| {
                            shell.launch_workspace_preset_with_toast(&slug, cx);
                        }) && cx.windows().contains(&main_handle)
                        {
                            owo_mux_core::log_event(
                                owo_mux_core::LogLevel::Error,
                                "menu.action",
                                None,
                                None,
                                &format!(
                                    "menu action {} failed: {err}",
                                    LaunchWorkspacePresetAction::name_for_type()
                                ),
                            );
                        }
                    });
                });
                on_window_action::<SaveWorkspacePresetAction, _>(
                    window_handle,
                    cx,
                    |shell, _window, cx| {
                        shell.save_workspace_preset_with_toast(
                            "default",
                            Some("Default Workspace"),
                            cx,
                        );
                    },
                );
                on_window_action::<OpenManageSessions, _>(
                    window_handle,
                    cx,
                    |shell, window, cx| {
                        shell.open_session_tracker(window, cx);
                    },
                );
                on_window_action::<EditCut, _>(window_handle, cx, |shell, _window, cx| {
                    shell.menu_edit_cut(cx);
                });
                on_window_action::<EditCopy, _>(window_handle, cx, |shell, _window, cx| {
                    shell.menu_edit_copy(cx);
                });
                on_window_action::<EditPaste, _>(window_handle, cx, |shell, window, cx| {
                    shell.menu_edit_paste(window, cx);
                });
                on_window_action::<EditSelectAll, _>(window_handle, cx, |shell, _window, cx| {
                    shell.menu_edit_select_all(cx);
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
                owo_mux_core::log_event(
                    owo_mux_core::LogLevel::Error,
                    "startup.window",
                    None,
                    None,
                    &format!("failed to open GPUI window: {err}"),
                );
                cx.quit();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_app_menus_includes_standard_macos_edit_menu_os_actions() {
        let menus = build_app_menus();
        assert_eq!(menus.len(), 3);
        assert_eq!(menus[1].name.as_ref(), "File");
        let edit_menu = &menus[2];
        assert_eq!(edit_menu.name.as_ref(), "Edit");

        assert_eq!(edit_menu.items.len(), 8);
        assert!(matches!(
            &edit_menu.items[0],
            MenuItem::Action {
                name,
                os_action: Some(OsAction::Undo),
                ..
            } if name.as_ref() == "Undo"
        ));
        assert!(matches!(
            &edit_menu.items[1],
            MenuItem::Action {
                name,
                os_action: Some(OsAction::Redo),
                ..
            } if name.as_ref() == "Redo"
        ));
        assert!(matches!(&edit_menu.items[2], MenuItem::Separator));
        assert!(matches!(
            &edit_menu.items[3],
            MenuItem::Action {
                name,
                os_action: Some(OsAction::Cut),
                ..
            } if name.as_ref() == "Cut"
        ));
        assert!(matches!(
            &edit_menu.items[4],
            MenuItem::Action {
                name,
                os_action: Some(OsAction::Copy),
                ..
            } if name.as_ref() == "Copy"
        ));
        assert!(matches!(
            &edit_menu.items[5],
            MenuItem::Action {
                name,
                os_action: Some(OsAction::Paste),
                ..
            } if name.as_ref() == "Paste"
        ));
        assert!(matches!(&edit_menu.items[6], MenuItem::Separator));
        assert!(matches!(
            &edit_menu.items[7],
            MenuItem::Action {
                name,
                os_action: Some(OsAction::SelectAll),
                ..
            } if name.as_ref() == "Select All"
        ));
    }
}
