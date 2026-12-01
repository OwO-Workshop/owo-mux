//! GPUI desktop shell and real macOS adapters for Code Buddy.

pub mod artifact_server;
mod cockpit_shell;
mod ghostty_backend;
mod local_pty;
mod macos_power;
mod panels;
mod remote_tmux;
mod terminal_canvas;
mod theme;

use gpui::{
    App, Application, Bounds, KeyBinding, Menu, MenuItem, TitlebarOptions, WindowBounds,
    WindowOptions, actions, prelude::*, px, size,
};

pub use cockpit_shell::CockpitShell;
pub use ghostty_backend::GhosttyTerminalBackend;
pub use local_pty::LocalPtySessionBackend;
pub use macos_power::MacOsPowerAssertion;
pub use remote_tmux::{
    DiscoveredRemotePane, MultiHostSessionBackend, RemoteConnectionStatus,
    RemoteTmuxSessionBackend, TmuxTransport, TmuxTransportConnection,
};

actions!(code_buddy, [QuitApp, JumpNextAttention]);

/// Launches the native macOS GPUI 4-panel Code Buddy desktop window.
pub fn launch_app() {
    Application::new().run(|cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("cmd-q", QuitApp, None),
            KeyBinding::new("cmd-shift-u", JumpNextAttention, None),
        ]);
        cx.on_action(|_: &QuitApp, cx| cx.quit());
        cx.set_menus(vec![Menu {
            name: "Code Buddy".into(),
            items: vec![
                MenuItem::action("Next Attention Session", JumpNextAttention),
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
                cx.new(|cx| CockpitShell::new(window, cx))
            },
        );

        match open_result {
            Ok(window_handle) => {
                // App-level fallback ensures Cmd+Shift+U and the menu item fire even if focus is unset.
                cx.on_action(move |_: &JumpNextAttention, cx| {
                    let _ = window_handle.update(cx, |shell, window, cx| {
                        shell.jump_next_attention_session(window, cx);
                    });
                });
            }
            Err(err) => {
                eprintln!("code-buddy failed to open GPUI window: {err}");
                cx.quit();
            }
        }
    });
}
