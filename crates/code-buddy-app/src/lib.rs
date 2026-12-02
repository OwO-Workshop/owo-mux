//! GPUI desktop shell and real macOS adapters for Code Buddy.

pub mod artifact_server;
pub mod buddy_sprites;
mod cockpit_shell;
pub mod control_socket;
pub mod file_drop;
pub mod file_index;
mod gh_tickets;
mod ghostty_backend;
mod local_pty;
mod macos_power;
pub mod macos_qos;
mod panels;
pub mod remote_artifact;
mod remote_tmux;
mod sidebar_rename;
pub mod standard_pack;
mod terminal_canvas;
mod theme;
pub mod wakeup;
mod worktree_dispatch;

use std::path::PathBuf;

use gpui::{
    App, Application, Bounds, KeyBinding, Menu, MenuItem, TitlebarOptions, WindowBounds,
    WindowOptions, actions, prelude::*, px, size,
};

pub use cockpit_shell::CockpitShell;
pub use gh_tickets::{
    CommandOutput, GhCommandRunner, GhTicketSource, SystemGhRunner, load_tickets_config,
    load_tickets_config_from_path, parse_gh_issue_json, parse_gh_issues_json,
};
pub use ghostty_backend::GhosttyTerminalBackend;
pub use local_pty::LocalPtySessionBackend;
pub use macos_power::{MacOsPowerAssertion, probe_macos_power_environment};
pub use macos_qos::{
    ScopedThreadQos, ThreadQosClass, apply_thread_qos, current_thread_qos, set_current_thread_qos,
};
pub use remote_tmux::{
    DiscoveredRemotePane, LocalSessionBackend, LocalTmuxTransport, MultiHostSessionBackend,
    RemoteConnectionStatus, RemoteTmuxOptions, RemoteTmuxSessionBackend, TmuxTransport,
    TmuxTransportConnection, parse_tmux_version, probe_local_tmux_binary_from,
};
pub use sidebar_rename::{InlineRenameOutcome, InlineSessionRename, MAX_SESSION_TITLE_CHARS};
pub use wakeup::{WakeupReceiver, WakeupSignal, wakeup_channel};
pub use worktree_dispatch::{
    DispatchSpawnCommand, PreparedWorktree, build_dispatch_spawn_command,
    build_remote_git_probe_command, build_remote_git_probe_ssh_args, build_remote_worktree_script,
    classify_remote_git_probe_output, decode_working_directory_path, discover_git_repo_from_dir,
    discover_remote_git_repo_from_dir, prepare_worktree_for_host, shell_single_quote,
};

actions!(
    code_buddy,
    [
        QuitApp,
        ResetLayout,
        ToggleCommandPalette,
        ToggleTicketsKanban
    ]
);

/// Runtime launch options controlling the desktop app's `0o600` Unix control socket.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    /// Explicitly opts into `orchestrate` MCP tools on the desktop app's control socket.
    pub allow_orchestrate: bool,
    /// Optional override for the control Unix domain socket path.
    pub socket_path: Option<PathBuf>,
}

/// Launches the native macOS GPUI Code Buddy desktop window with default options.
pub fn launch_app() {
    launch_app_with_options(LaunchOptions::default());
}

/// Launches the native macOS GPUI Code Buddy desktop window with explicit `LaunchOptions`.
///
/// Binds global menu actions (`Cmd+Q`, `Cmd+K`, `Cmd+Shift+K`, `Cmd+Shift+0`), opens a centered
/// `CockpitShell` window, hooks `sessions.json` persistence, `tmux -C` client detach, and
/// `control.sock` cleanup on app quit, and exits if window creation fails.
pub fn launch_app_with_options(options: LaunchOptions) {
    Application::new().run(move |cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("cmd-q", QuitApp, None),
            KeyBinding::new("cmd-k", ToggleCommandPalette, None),
            KeyBinding::new("cmd-shift-k", ToggleTicketsKanban, None),
            KeyBinding::new("cmd-shift-0", ResetLayout, None),
        ]);
        cx.on_action(|_: &QuitApp, cx| cx.quit());
        cx.set_menus(vec![Menu {
            name: "Code Buddy".into(),
            items: vec![
                MenuItem::action("Command Palette…", ToggleCommandPalette),
                MenuItem::action("Tickets Kanban Board", ToggleTicketsKanban),
                MenuItem::action("Reset Panel Layout", ResetLayout),
                MenuItem::action("Quit Code Buddy", QuitApp),
            ],
        }]);
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(
            None,
            size(
                px(theme::DEFAULT_WINDOW_WIDTH_PX),
                px(theme::DEFAULT_WINDOW_HEIGHT_PX),
            ),
            cx,
        );

        let open_result = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Code Buddy".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| {
                cx.activate(true);
                cx.new(|cx| CockpitShell::new_with_options(options.clone(), window, cx))
            },
        );

        match open_result {
            Ok(window_handle) => {
                // App-level fallback ensures Reset Layout fires even if focus is unset.
                cx.on_action(move |_: &ResetLayout, cx| {
                    let _ = window_handle.update(cx, |shell, window, cx| {
                        if !shell.has_open_modal_overlay() {
                            shell.reset_panel_layout(window, cx);
                        }
                    });
                });
                cx.on_action(move |_: &ToggleCommandPalette, cx| {
                    let _ = window_handle.update(cx, |shell, window, cx| {
                        shell.toggle_command_palette(window, cx);
                    });
                });
                cx.on_action(move |_: &ToggleTicketsKanban, cx| {
                    let _ = window_handle.update(cx, |shell, window, cx| {
                        shell.toggle_tickets_kanban(window, cx);
                    });
                });
                // Persist sessions, detach tmux clients, and unlink control.sock before `[NSApp terminate:]` bypasses Rust `Drop` on Cmd+Q.
                cx.on_app_quit(move |cx| {
                    let _ = window_handle.update(cx, |shell, _window, _cx| {
                        shell.persist_sessions_on_quit();
                        shell.shutdown_sessions();
                        shell.shutdown_control_socket();
                        shell.cleanup_remote_artifact_cache();
                    });
                    async {}
                })
                .detach();
            }
            Err(err) => {
                eprintln!("code-buddy failed to open GPUI window: {err}");
                cx.quit();
            }
        }
    });
}
