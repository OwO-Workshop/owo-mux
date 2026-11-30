//! GPUI desktop shell and real macOS adapters for Code Buddy.

mod cockpit_view;
mod ghostty_backend;
mod local_pty;
mod terminal_canvas;
mod theme;

use gpui::{
    App, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size,
};

pub use cockpit_view::CockpitView;
pub use ghostty_backend::GhosttyTerminalBackend;
pub use local_pty::LocalPtySessionBackend;
pub use terminal_canvas::compute_terminal_size_from_pixels;

/// Launches the native macOS GPUI 4-panel Code Buddy desktop window.
pub fn launch_app() {
    Application::new().run(|cx: &mut App| {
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
                cx.new(|cx| CockpitView::new(window, cx))
            },
        );

        if let Err(err) = open_result {
            eprintln!("code-buddy failed to open GPUI window: {err}");
            cx.quit();
        }
    });
}
