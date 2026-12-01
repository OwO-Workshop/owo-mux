use std::path::PathBuf;
use std::time::{Duration, Instant};

use code_buddy_core::{
    ArtifactResolver, ArtifactWebViewPlan, CoreError, ResolvedArtifact, WebViewBounds,
};
use gpui::{Bounds, Context, MouseButton, Pixels, Window, canvas, div, prelude::*, px, rgb};
use wry::dpi::{LogicalPosition, LogicalSize};
use wry::{Rect, WebView, WebViewBuilder};

use crate::artifact_server::{
    ArtifactServer, materialize_sample_html_artifact, materialize_sample_wasm_artifact,
};
use crate::cockpit_shell::CockpitShell;
use crate::theme;

/// Fixed logical width of the non-overlapping docked Artifact / WASM leaf Panel.
const ARTIFACT_PANEL_WIDTH_PX: f32 = 460.0;
/// Poll interval for checking local HTML / Rust → WASM files on disk for hot-reload.
const HOT_RELOAD_POLL_INTERVAL: Duration = Duration::from_millis(350);
/// Folder name under `std::env::temp_dir()` for the editable sample Rust → WASM visualization module.
const SAMPLE_WASM_DIR_NAME: &str = "code-buddy-sample-wasm";
/// Folder name under `std::env::temp_dir()` for the editable sample local HTML/CSS/SVG Artifact.
const SAMPLE_HTML_DIR_NAME: &str = "code-buddy-sample-html";

/// Lazily-mounted docked `wry` (`WKWebView`) host and loopback asset server manager.
///
/// Guarantees zero WebKit helper processes and zero loopback threads while the Artifact Panel
/// is closed or idle. Calling `close()` drops `wry::WebView` (detaching its child `NSView`)
/// and shuts down `ArtifactServer`.
pub struct ArtifactPanelHost {
    plan: ArtifactWebViewPlan,
    server: Option<ArtifactServer>,
    webview: Option<WebView>,
    active_url: Option<String>,
    webview_hidden: bool,
    revision: u64,
    last_reload_check: Instant,
    error_message: Option<String>,
}

impl ArtifactPanelHost {
    /// Creates an idle Artifact Panel host with zero WebKit processes and no server thread.
    pub fn new() -> Self {
        Self {
            plan: ArtifactWebViewPlan::new(),
            server: None,
            webview: None,
            active_url: None,
            webview_hidden: false,
            revision: 0,
            last_reload_check: Instant::now(),
            error_message: None,
        }
    }

    /// Returns whether a native `wry::WebView` (`WKWebView`) is currently mounted.
    pub fn is_webview_mounted(&self) -> bool {
        self.webview.is_some()
    }

    /// Returns whether the local loopback `ArtifactServer` is currently running.
    #[cfg(test)]
    pub fn is_server_running(&self) -> bool {
        self.server.is_some()
    }

    /// Returns the active validated Artifact, if any.
    pub fn active_artifact(&self) -> Option<&ResolvedArtifact> {
        self.plan.active_artifact()
    }

    /// Returns the active resolved URL (remote `http(s)://` or loopback `http://127.0.0.1:...`).
    #[cfg(test)]
    pub fn active_url(&self) -> Option<&str> {
        self.active_url.as_deref()
    }

    /// Returns the current hot-reload revision counter for local/WASM Artifacts.
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Returns the last user-visible error message for the Artifact Panel header.
    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    /// Records an error message without mounting WebKit.
    pub fn set_error(&mut self, message: impl Into<String>) {
        self.error_message = Some(message.into());
    }

    /// Updates panel visibility; hiding immediately tears down WebKit and the loopback server.
    pub fn set_panel_visible(&mut self, visible: bool) {
        if visible {
            self.plan.set_panel_open(true);
        } else {
            self.close();
        }
    }

    /// Parses and opens a user-provided URL or local filesystem path (HTML file, folder, or WASM dir).
    pub fn open_user_input(&mut self, raw_input: &str) -> Result<(), CoreError> {
        let target = ArtifactResolver::parse_user_input(raw_input)
            .map_err(|err| CoreError::backend("parse artifact input", err.to_string()))?;
        let resolved = ArtifactResolver::resolve_target(&target)
            .map_err(|err| CoreError::backend("resolve artifact target", err.to_string()))?;
        self.open_artifact(resolved)
    }

    /// Materializes (if needed) and opens the built-in Rust → WASM visualization module.
    pub fn open_sample_wasm(&mut self) -> Result<(), CoreError> {
        let dir = sample_artifact_dir(SAMPLE_WASM_DIR_NAME);
        let resolved = materialize_sample_wasm_artifact(&dir)?;
        self.open_artifact(resolved)
    }

    /// Materializes (if needed) and opens the built-in local HTML/CSS/SVG Artifact folder.
    pub fn open_sample_html(&mut self) -> Result<(), CoreError> {
        let dir = sample_artifact_dir(SAMPLE_HTML_DIR_NAME);
        let resolved = materialize_sample_html_artifact(&dir)?;
        self.open_artifact(resolved)
    }

    /// Activates a validated `ResolvedArtifact` and navigates the mounted `WKWebView` if present.
    pub fn open_artifact(&mut self, artifact: ResolvedArtifact) -> Result<(), CoreError> {
        let target_url = match &artifact {
            ResolvedArtifact::Url { url } => {
                if let Some(server) = &self.server {
                    server.unmount();
                }
                self.revision = 0;
                url.clone()
            }
            ResolvedArtifact::LocalFile { .. }
            | ResolvedArtifact::LocalDirectory { .. }
            | ResolvedArtifact::WasmModule { .. } => {
                if self.server.is_none() {
                    self.server = Some(ArtifactServer::start()?);
                }
                let server = self.server.as_ref().ok_or_else(|| {
                    CoreError::backend("artifact server", "loopback server failed to initialize")
                })?;
                let mounted_url = server.mount(artifact.clone())?;
                self.revision = server.revision();
                mounted_url
            }
        };

        self.plan.open_artifact(artifact);
        self.active_url = Some(target_url.clone());
        self.last_reload_check = Instant::now();
        self.error_message = None;

        if let Some(webview) = &self.webview
            && let Err(err) = webview.load_url(&target_url)
        {
            let message = format!("failed to navigate artifact webview: {err}");
            self.error_message = Some(message.clone());
            return Err(CoreError::backend("load artifact URL", message));
        }

        Ok(())
    }

    /// Reloads the mounted `WKWebView` (no-op if no WebView is mounted yet).
    pub fn reload(&mut self) -> Result<(), CoreError> {
        let Some(webview) = &self.webview else {
            return Ok(());
        };
        if let Err(err) = webview.reload() {
            let message = format!("failed to reload artifact webview: {err}");
            self.error_message = Some(message.clone());
            return Err(CoreError::backend("reload artifact webview", message));
        }
        self.error_message = None;
        Ok(())
    }

    /// Tears down `wry::WebView` and `ArtifactServer` so zero WebKit RAM or threads remain.
    pub fn close(&mut self) {
        self.webview = None;
        self.server = None;
        self.active_url = None;
        self.webview_hidden = false;
        self.revision = 0;
        self.error_message = None;
        self.plan.close();
    }

    /// Polls disk metadata for the active local/WASM Artifact and hot-reloads `WKWebView` on change.
    ///
    /// Returns `true` when a hot-reload fired so GPUI can refresh the header revision badge.
    pub fn poll_hot_reload(&mut self) -> bool {
        if !self.plan.is_panel_open() || self.server.is_none() {
            return false;
        }
        if self.last_reload_check.elapsed() < HOT_RELOAD_POLL_INTERVAL {
            return false;
        }
        self.last_reload_check = Instant::now();

        let poll_result = match &self.server {
            Some(server) => server.poll_hot_reload(),
            None => return false,
        };

        match poll_result {
            Ok(Some(new_revision)) => {
                self.revision = new_revision;
                if let Some(webview) = &self.webview
                    && let Err(err) = webview.reload()
                {
                    self.error_message = Some(format!("hot-reload failed: {err}"));
                }
                true
            }
            Ok(None) => false,
            Err(err) => {
                self.error_message = Some(err.to_string());
                true
            }
        }
    }

    /// Lazily mounts or resizes the child `wry::WebView` to match GPUI's non-overlapping leaf rect.
    pub fn sync_bounds(&mut self, bounds: Bounds<Pixels>, window: &mut Window) {
        let Some(url) = self.active_url.clone() else {
            self.webview = None;
            return;
        };
        if !self.plan.should_mount_webview() {
            self.webview = None;
            return;
        }

        let Some(logical_bounds) = WebViewBounds::from_logical(
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
        ) else {
            if let Some(webview) = &self.webview {
                let _ = webview.set_visible(false);
                self.webview_hidden = true;
            }
            return;
        };

        let wry_rect = to_wry_rect(logical_bounds);

        if self.webview.is_none() {
            match WebViewBuilder::new()
                .with_url(&url)
                .with_bounds(wry_rect)
                .with_visible(true)
                .build_as_child(window)
            {
                Ok(webview) => {
                    self.webview = Some(webview);
                    self.webview_hidden = false;
                    self.plan.update_bounds(logical_bounds);
                    self.error_message = None;
                }
                Err(err) => {
                    self.error_message = Some(format!("failed to mount WKWebView: {err}"));
                }
            }
            return;
        }

        let bounds_changed = self.plan.update_bounds(logical_bounds);
        if let Some(webview) = &self.webview {
            if bounds_changed && let Err(err) = webview.set_bounds(wry_rect) {
                self.error_message = Some(format!("failed to sync WebView bounds: {err}"));
            }
            if self.webview_hidden {
                if let Err(err) = webview.set_visible(true) {
                    self.error_message = Some(format!("failed to show WebView: {err}"));
                } else {
                    self.webview_hidden = false;
                }
            }
        }
    }
}

impl Default for ArtifactPanelHost {
    fn default() -> Self {
        Self::new()
    }
}

/// Renders the non-overlapping docked Artifact / Rust → WASM leaf Panel.
///
/// The GPUI header controls live strictly above the `WKWebView` leaf canvas so no GPUI chrome
/// ever overlaps native AppKit `WKWebView` bounds.
pub(crate) fn render_artifact_panel(
    host: &ArtifactPanelHost,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let active_artifact = host.active_artifact();
    let badge_text = active_artifact.map_or("Idle", |artifact| artifact.kind().badge_label());
    let title_text = active_artifact.map_or_else(
        || "Artifact & WASM Panel".to_string(),
        ResolvedArtifact::display_label,
    );
    let revision_text = if host.revision() > 0 {
        Some(format!("rev {}", host.revision()))
    } else {
        None
    };
    let has_active_artifact = active_artifact.is_some();
    let error_banner = host.error_message().map(ToOwned::to_owned);
    let shell_entity = cx.entity().clone();

    let webview_slot = canvas(
        move |bounds, window, cx| {
            shell_entity.update(cx, |shell, _cx| {
                shell.sync_artifact_webview_bounds(bounds, window);
            });
        },
        |_bounds, (), _window, _cx| {},
    )
    .size_full();

    div()
        .id("docked-artifact-panel")
        .flex_shrink_0()
        .w(px(ARTIFACT_PANEL_WIDTH_PX))
        .h_full()
        .min_h_0()
        .flex()
        .flex_col()
        .bg(rgb(theme::BG_PANEL))
        .border_l_1()
        .border_color(rgb(theme::BORDER_SUBTLE))
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_2()
                .px_3()
                .py_2p5()
                .border_b_1()
                .border_color(rgb(theme::BORDER_SUBTLE))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgb(theme::BG_SURFACE_ACTIVE))
                                        .border_1()
                                        .border_color(rgb(theme::BORDER_ACCENT))
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_PRIMARY))
                                        .child(badge_text),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(theme::TEXT_PRIMARY))
                                        .child(title_text),
                                )
                                .when_some(revision_text, |el, rev| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(rgb(theme::STATUS_RUNNING))
                                            .child(rev),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .id("artifact-reload-button")
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .bg(rgb(theme::BG_SURFACE))
                                        .border_1()
                                        .border_color(rgb(theme::BORDER_SUBTLE))
                                        .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_PRIMARY))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|shell, _, _window, cx| {
                                                shell.reload_artifact_panel(cx);
                                            }),
                                        )
                                        .child("Reload"),
                                )
                                .child(
                                    div()
                                        .id("artifact-close-button")
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .bg(rgb(theme::BG_SURFACE))
                                        .border_1()
                                        .border_color(rgb(theme::BORDER_SUBTLE))
                                        .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|shell, _, _window, cx| {
                                                shell.close_artifact_panel(cx);
                                            }),
                                        )
                                        .child("Close"),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .id("artifact-open-sample-wasm")
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .bg(rgb(theme::ACCENT_PRIMARY))
                                .hover(|style| style.bg(rgb(theme::ACCENT_PRIMARY_HOVER)))
                                .text_xs()
                                .text_color(rgb(theme::TEXT_PRIMARY))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        shell.open_sample_wasm_artifact(cx);
                                    }),
                                )
                                .child("Sample WASM"),
                        )
                        .child(
                            div()
                                .id("artifact-open-sample-html")
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .bg(rgb(theme::BG_SURFACE))
                                .border_1()
                                .border_color(rgb(theme::BORDER_SUBTLE))
                                .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
                                .text_xs()
                                .text_color(rgb(theme::TEXT_PRIMARY))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        shell.open_sample_html_artifact(cx);
                                    }),
                                )
                                .child("Sample HTML"),
                        )
                        .child(
                            div()
                                .id("artifact-open-clipboard")
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .bg(rgb(theme::BG_SURFACE))
                                .border_1()
                                .border_color(rgb(theme::BORDER_SUBTLE))
                                .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
                                .text_xs()
                                .text_color(rgb(theme::TEXT_PRIMARY))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        shell.open_clipboard_artifact(cx);
                                    }),
                                )
                                .child("Paste URL / Path"),
                        ),
                )
                .when_some(error_banner, |el, message| {
                    el.child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .bg(rgb(theme::STATUS_ERROR))
                            .text_xs()
                            .text_color(rgb(theme::BG_WINDOW))
                            .child(message),
                    )
                }),
        )
        .child(if has_active_artifact {
            div()
                .flex_1()
                .w_full()
                .min_h_0()
                .bg(rgb(theme::BG_WINDOW))
                .child(webview_slot)
        } else {
            div()
                .flex_1()
                .w_full()
                .min_h_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .px_5()
                .bg(rgb(theme::BG_WINDOW))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(theme::TEXT_PRIMARY))
                        .child("WebKit unmounted (0 MB idle)"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(
                            "Open Sample WASM, Sample HTML, or copy an http(s) URL / local HTML folder path and click Paste URL / Path.",
                        ),
                )
        })
}

fn sample_artifact_dir(folder_name: &str) -> PathBuf {
    std::env::temp_dir().join(folder_name)
}

fn to_wry_rect(bounds: WebViewBounds) -> Rect {
    Rect {
        position: LogicalPosition::new(f64::from(bounds.x), f64::from(bounds.y)).into(),
        size: LogicalSize::new(f64::from(bounds.width), f64::from(bounds.height)).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use code_buddy_core::ArtifactKind;

    #[test]
    fn host_starts_lazy_with_zero_webview_or_server() {
        let host = ArtifactPanelHost::new();
        assert!(!host.is_webview_mounted());
        assert!(!host.is_server_running());
        assert_eq!(host.active_artifact(), None);
        assert_eq!(host.active_url(), None);
        assert_eq!(host.revision(), 0);
    }

    #[test]
    fn opening_url_artifact_does_not_spawn_local_server_and_close_resets_state()
    -> Result<(), CoreError> {
        let mut host = ArtifactPanelHost::new();
        host.open_user_input("https://localhost:3000/preview")?;

        assert!(!host.is_webview_mounted());
        assert!(!host.is_server_running());
        assert_eq!(host.active_url(), Some("https://localhost:3000/preview"));
        assert_eq!(
            host.active_artifact().map(ResolvedArtifact::kind),
            Some(ArtifactKind::LiveUrl)
        );

        host.close();
        assert!(!host.is_webview_mounted());
        assert!(!host.is_server_running());
        assert_eq!(host.active_url(), None);
        assert_eq!(host.active_artifact(), None);
        Ok(())
    }

    #[test]
    fn opening_sample_wasm_starts_loopback_server_and_close_tears_down() -> Result<(), CoreError> {
        let mut host = ArtifactPanelHost::new();
        host.open_sample_wasm()?;

        assert!(host.is_server_running());
        assert!(!host.is_webview_mounted());
        assert!(host.active_url().is_some_and(
            |url| url.starts_with("http://127.0.0.1:") && url.ends_with("/index.html")
        ));
        assert_eq!(
            host.active_artifact().map(ResolvedArtifact::kind),
            Some(ArtifactKind::WasmModuleDirectory)
        );
        assert!(host.revision() >= 1);

        host.close();
        assert!(!host.is_server_running());
        assert!(!host.is_webview_mounted());
        assert_eq!(host.revision(), 0);
        Ok(())
    }

    #[test]
    fn invalid_user_input_fails_cleanly_without_spawning_server() {
        let mut host = ArtifactPanelHost::new();
        let result = host.open_user_input("javascript:alert(1)");
        assert!(result.is_err());
        assert!(!host.is_server_running());
        assert!(!host.is_webview_mounted());
    }
}
