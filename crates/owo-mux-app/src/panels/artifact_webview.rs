#[cfg(test)]
use std::path::Path;

use gpui::{AnyElement, Context, FontWeight, MouseButton, div, prelude::*, rgb};
#[cfg(test)]
use owo_mux_core::{ArtifactError, ArtifactResolver, DiscoveredArtifactKind};
use owo_mux_core::{
    CoreError, DiscoveredArtifact, DiscoveredArtifactTarget, HostId, ResolvedArtifact, ThemeColors,
    WebViewBounds, is_degenerate_artifact_title,
};
use wry::WebView;

#[cfg(test)]
use crate::artifact_server::materialize_sample_wasm_artifact;
use crate::artifact_server::{ArtifactHotReloadHandle, ArtifactServer};
use crate::cockpit_shell::CockpitShell;
use crate::panels::simple_tooltip_builder;
use crate::remote_artifact::{RemoteArtifactError, remote_artifact_pull_display_path};

/// Empty-state heading rendered in the Artifacts tab when the active Session has zero valid artifacts (`PROG-051`).
pub(crate) const EMPTY_ARTIFACTS_HEADING: &str = "No artifacts";

/// Filters out degenerate discovered artifacts whose title is empty, whitespace-only, or dot/ellipsis-only (`RULE-027`).
pub(crate) fn filter_valid_artifacts(items: &[DiscoveredArtifact]) -> Vec<&DiscoveredArtifact> {
    items
        .iter()
        .filter(|item| !is_degenerate_artifact_title(&item.title))
        .collect()
}

/// Borrowed active-Session HTML artifacts and inline status banners passed into `render_artifact_tab_content`.
#[derive(Clone, Copy)]
pub(crate) struct ArtifactListProps<'a> {
    /// Auto-detected HTML artifacts for the currently active Session ordered newest-first.
    pub(crate) items: &'a [DiscoveredArtifact],
    /// Local Host identifier used to format local vs. remote Host subtitles cleanly.
    pub(crate) local_host_id: &'a HostId,
    /// Optional non-blocking loading banner displayed while a remote SSH HTML artifact pull is in flight.
    pub(crate) loading_status: Option<&'a str>,
    /// Optional inline error banner displayed when a remote SSH pull or browser open fails.
    pub(crate) error_message: Option<&'a str>,
    /// `true` when `error_message` originated from an unconfigured remote Host so the banner offers `"Configure"`.
    pub(crate) show_configure_hosts: bool,
}

/// Headless Artifact host and loopback asset server manager retained for MCP commands and tests.
///
/// Field declaration order is load-bearing: `webview` drops before `server` if ever populated.
pub struct ArtifactPanelHost {
    /// Reserved native `WKWebView` slot (never mounted by the browser-only Artifacts tab UI).
    webview: Option<WebView>,
    /// Local loopback HTTP server serving local HTML/WASM Artifacts and tracking hot-reload revisions.
    server: Option<ArtifactServer>,
    /// Validated Artifact currently open in the host, if any.
    active_artifact: Option<ResolvedArtifact>,
    /// Optional header display title override supplied via MCP (`open_artifact` / `register_wasm_panel`).
    custom_title: Option<String>,
    /// Active URL currently loaded or queued for loading in `WKWebView`.
    active_url: Option<String>,
    /// Last logical window bounds applied to `WKWebView`, invalidated when re-shown to avoid stale frames.
    synced_bounds: Option<WebViewBounds>,
    /// URL whose last native `WKWebView` mount attempt failed, latching retries until reload or target change.
    failed_mount_url: Option<String>,
    /// Desired visibility controlled by the right-drawer tab state (`true` when the Artifacts tab is open).
    desired_visible: bool,
    /// Cached native `NSView` hidden flag mirroring the last successful `webview.set_visible` call.
    webview_hidden: bool,
    /// Monotonic hot-reload revision reported by `server` for local/WASM Artifacts, or `None` for URLs.
    revision: Option<u64>,
    /// Latest user-visible fetch, open, or MCP error banner shown in the Artifacts tab.
    error_message: Option<String>,
    /// `true` when `error_message` came from `RemoteArtifactError::UnconfiguredHost` so the banner offers `"Configure"`.
    show_configure_hosts: bool,
}

impl ArtifactPanelHost {
    /// Creates an idle Artifact Panel host with zero WebKit instances and no loopback server thread.
    pub fn new() -> Self {
        Self {
            webview: None,
            server: None,
            active_artifact: None,
            custom_title: None,
            active_url: None,
            synced_bounds: None,
            failed_mount_url: None,
            desired_visible: true,
            webview_hidden: false,
            revision: None,
            error_message: None,
            show_configure_hosts: false,
        }
    }

    /// Returns whether the Artifact host is currently visible (shown on the active Artifacts tab).
    pub const fn is_visible(&self) -> bool {
        self.desired_visible
    }

    /// Invalidates cached `WKWebView` bounds so the next GPUI layout pass issues an authoritative `set_bounds` call.
    pub fn invalidate_bounds(&mut self) {
        self.synced_bounds = None;
    }

    /// Shows or hides the mounted native `WKWebView` without destroying the active Artifact or server.
    pub fn set_visible(&mut self, visible: bool) {
        self.desired_visible = visible;
        if visible {
            self.synced_bounds = None;
        } else {
            self.set_mounted_webview_visible(false);
        }
    }

    /// Applies `webview.set_visible(visible)` on the mounted `WKWebView` when its hidden state differs.
    fn set_mounted_webview_visible(&mut self, visible: bool) {
        let should_be_hidden = !visible;
        if let Some(webview) = &self.webview
            && self.webview_hidden != should_be_hidden
        {
            match webview.set_visible(visible) {
                Ok(()) => self.webview_hidden = should_be_hidden,
                Err(err) => {
                    let action = if visible { "show" } else { "hide" };
                    self.set_error(format!("failed to {action} WebView: {err}"));
                }
            }
        }
    }

    /// Returns whether a native `wry::WebView` (`WKWebView`) is currently mounted.
    #[cfg(test)]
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
        self.active_artifact.as_ref()
    }

    /// Sets an optional display title override (for example from MCP `open_artifact` / `register_wasm_panel`).
    pub fn set_custom_title(&mut self, title: Option<String>) {
        self.custom_title = title;
    }

    /// Returns the active display title override, if any.
    pub fn custom_title(&self) -> Option<&str> {
        self.custom_title.as_deref()
    }

    /// Returns the active resolved URL (remote `http(s)://` or loopback `http://127.0.0.1:...`).
    pub fn active_url(&self) -> Option<&str> {
        self.active_url.as_deref()
    }

    /// Returns the current hot-reload revision counter for local/WASM Artifacts, or `None` for URLs.
    pub const fn revision(&self) -> Option<u64> {
        self.revision
    }

    /// Returns the last user-visible error message for the Artifacts tab banner.
    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    /// Returns `true` when the current Artifacts error banner should show the `"Configure"` Hosts button.
    pub const fn show_configure_hosts(&self) -> bool {
        self.show_configure_hosts
    }

    /// Records an error message without mounting WebKit, clearing any previous `"Configure"` action.
    pub fn set_error(&mut self, message: impl Into<String>) {
        self.error_message = Some(message.into());
        self.show_configure_hosts = false;
    }

    /// Records a typed `RemoteArtifactError`, enabling `"Configure"` only for `UnconfiguredHost` (`#169`, `PROG-069`).
    pub fn set_remote_error(&mut self, err: &RemoteArtifactError) {
        self.error_message = Some(err.to_string());
        self.show_configure_hosts = matches!(err, RemoteArtifactError::UnconfiguredHost { .. });
    }

    /// Clears any displayed Artifacts error banner and `"Configure"` action without modifying WebKit state.
    pub fn clear_error(&mut self) {
        self.error_message = None;
        self.show_configure_hosts = false;
    }

    /// Returns a thread-safe hot-reload handle when a local/WASM loopback server is active.
    pub fn hot_reload_handle(&self) -> Option<ArtifactHotReloadHandle> {
        self.server.as_ref().map(ArtifactServer::hot_reload_handle)
    }

    /// Parses and opens a user-provided URL or local filesystem path in a single pass.
    #[cfg(test)]
    pub fn open_user_input(&mut self, raw_input: &str) -> Result<(), ArtifactError> {
        let resolved = ArtifactResolver::resolve_user_input(raw_input)?;
        self.open_artifact(resolved)
            .map_err(|err| ArtifactError::Io {
                context: "open artifact".into(),
                message: err.to_string(),
            })
    }

    /// Materializes (if needed) and opens the built-in sample WASM bundle inside `directory`.
    #[cfg(test)]
    pub fn open_sample_wasm_in_directory(&mut self, directory: &Path) -> Result<(), CoreError> {
        let resolved = materialize_sample_wasm_artifact(directory)?;
        self.open_artifact(resolved)
    }

    /// Activates a validated `ResolvedArtifact` and navigates the mounted `WKWebView` if present.
    pub fn open_artifact(&mut self, artifact: ResolvedArtifact) -> Result<(), CoreError> {
        let (target_url, next_revision, newly_started_server, drop_existing_server) =
            match &artifact {
                ResolvedArtifact::Url { url } => (url.clone(), None, None, true),
                ResolvedArtifact::LocalFile { .. }
                | ResolvedArtifact::LocalDirectory { .. }
                | ResolvedArtifact::WasmModule { .. } => {
                    if let Some(existing_server) = &self.server {
                        let mounted_url = existing_server.mount(artifact.clone())?;
                        let revision = existing_server.revision()?;
                        (mounted_url, revision, None, false)
                    } else {
                        let fresh_server = ArtifactServer::start()?;
                        let mounted_url = fresh_server.mount(artifact.clone())?;
                        let revision = fresh_server.revision()?;
                        (mounted_url, revision, Some(fresh_server), false)
                    }
                }
            };

        if let Some(webview) = &self.webview
            && let Err(err) = webview.load_url(&target_url)
        {
            let message = format!("failed to navigate artifact webview: {err}");
            self.set_error(message.clone());
            return Err(CoreError::backend("load artifact URL", message));
        }

        if drop_existing_server {
            self.server = None;
        } else if let Some(fresh_server) = newly_started_server {
            self.server = Some(fresh_server);
        }

        self.active_artifact = Some(artifact);
        self.custom_title = None;
        self.active_url = Some(target_url);
        self.failed_mount_url = None;
        self.revision = next_revision;
        self.clear_error();
        Ok(())
    }

    /// Reloads the active Artifact (and mounted `WKWebView`) and clears any previous mount failure latch.
    pub fn reload(&mut self) -> Result<(), CoreError> {
        if self.active_artifact.is_none() {
            return Err(CoreError::backend(
                "reload artifact",
                "no active artifact to reload",
            ));
        }
        self.failed_mount_url = None;
        let Some(webview) = &self.webview else {
            return Ok(());
        };
        if let Err(err) = webview.reload() {
            let message = format!("failed to reload artifact webview: {err}");
            self.set_error(message.clone());
            return Err(CoreError::backend("reload artifact webview", message));
        }
        self.clear_error();
        Ok(())
    }

    /// Applies a hot-reload revision discovered on the background executor and reloads `WKWebView`.
    pub fn apply_hot_reload(&mut self, new_revision: u64) {
        self.revision = Some(new_revision);
        if let Some(webview) = &self.webview {
            if let Err(err) = webview.reload() {
                self.set_error(format!("hot-reload failed: {err}"));
            } else {
                self.clear_error();
            }
        } else {
            self.clear_error();
        }
    }

    /// Tears down `wry::WebView` and `ArtifactServer` cleanly so zero WebViews or server threads remain.
    pub fn close(&mut self) {
        self.webview = None;
        self.server = None;
        self.active_artifact = None;
        self.custom_title = None;
        self.active_url = None;
        self.synced_bounds = None;
        self.failed_mount_url = None;
        self.webview_hidden = false;
        self.revision = None;
        self.clear_error();
    }
}

impl Default for ArtifactPanelHost {
    fn default() -> Self {
        Self::new()
    }
}

/// Renders the active-Session HTML Artifacts list inside the unified right-hand drawer.
///
/// Clicking any row or its right-side Open in Browser (`↗`) button opens local `.html` files
/// directly in the system browser or pulls remote HTML files over SSH to the session cache first.
pub(crate) fn render_artifact_tab_content(
    list: ArtifactListProps<'_>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let loading_banner = list.loading_status.map(ToOwned::to_owned);
    let error_banner = list.error_message.map(ToOwned::to_owned);
    let show_configure_hosts = list.show_configure_hosts;
    let has_status_banner = loading_banner.is_some() || error_banner.is_some();

    div()
        .id("docked-artifact-panel")
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .bg(rgb(colors.bg_window))
        .flex()
        .flex_col()
        .when(has_status_banner, |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .px_2p5()
                    .pt_2()
                    .pb_1()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .when_some(loading_banner, |banner_col, message| {
                        banner_col.child(
                            div()
                                .id("artifact-remote-loading-banner")
                                .px_2()
                                .py_1()
                                .rounded_sm()
                                .bg(rgb(colors.bg_surface_active))
                                .border_1()
                                .border_color(rgb(colors.border_accent))
                                .min_w_0()
                                .text_xs()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_color(rgb(colors.text_primary))
                                .child(message),
                        )
                    })
                    .when_some(error_banner, |banner_col, message| {
                        banner_col.child(
                            div()
                                .id("artifact-error-banner")
                                .px_2()
                                .py_1()
                                .rounded_sm()
                                .bg(rgb(colors.status_error))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(rgb(colors.bg_window))
                                        .child(message),
                                )
                                .when(show_configure_hosts, |banner| {
                                    banner.child(
                                        div()
                                            .id("artifact-error-configure-button")
                                            .flex_shrink_0()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_sm()
                                            .cursor_pointer()
                                            .bg(rgb(colors.bg_window))
                                            .border_1()
                                            .border_color(rgb(colors.border_subtle))
                                            .hover(move |style| {
                                                style.bg(rgb(colors.bg_surface_hover))
                                            })
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(colors.text_primary))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |shell, _, _, cx| {
                                                    cx.stop_propagation();
                                                    shell.open_settings_window(cx);
                                                }),
                                            )
                                            .child("Configure"),
                                    )
                                }),
                        )
                    }),
            )
        })
        .child(render_discovered_items_scroll_region(
            list.items,
            list.local_host_id,
            colors,
            cx,
        ))
}

/// Renders the scrollable list of active-Session HTML artifacts or a clean empty state.
fn render_discovered_items_scroll_region(
    items: &[DiscoveredArtifact],
    local_host_id: &HostId,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let valid_items = filter_valid_artifacts(items);
    if valid_items.is_empty() {
        return div()
            .id("artifact-discovered-full-scroll")
            .flex_1()
            .w_full()
            .min_h_0()
            .px_4()
            .py_6()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1p5()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(colors.text_primary))
                    .child(EMPTY_ARTIFACTS_HEADING),
            )
            .child(div().text_xs().text_color(rgb(colors.text_muted)).child(
                "HTML files and artifact.sh blocks from this Session appear here automatically.",
            ))
            .into_any_element();
    }

    let rows: Vec<AnyElement> = valid_items
        .into_iter()
        .enumerate()
        .map(|(idx, item)| {
            render_discovered_artifact_row(idx, item, local_host_id, colors, cx).into_any_element()
        })
        .collect();

    div()
        .id("artifact-discovered-full-scroll")
        .flex_1()
        .w_full()
        .min_h_0()
        .overflow_y_scroll()
        .p_2()
        .flex()
        .flex_col()
        .gap_1()
        .children(rows)
        .into_any_element()
}

/// Formats the subtle host/path metadata subtitle for a unified Artifact row (`#169`, `RULE-027`).
fn artifact_row_subtitle(item: &DiscoveredArtifact, local_host_id: &HostId) -> String {
    let host_label = if item.is_remote_file || &item.host_id != local_host_id {
        item.host_id.as_str()
    } else {
        "local"
    };
    match &item.target {
        DiscoveredArtifactTarget::FilePath(path) => format!("{host_label} \u{00B7} {path}"),
        DiscoveredArtifactTarget::RemotePull { .. } => {
            let explicit_title = item
                .is_explicit_artifact_block()
                .then_some(item.title.as_str());
            let store_path = remote_artifact_pull_display_path(explicit_title);
            format!("{host_label} \u{00B7} {store_path}")
        }
        DiscoveredArtifactTarget::Url(url) => url.clone(),
    }
}

/// Renders one unified clickable Artifact row with title, subtle host/path metadata, and right-side Open in Browser (`↗`) button.
fn render_discovered_artifact_row(
    index: usize,
    item: &DiscoveredArtifact,
    local_host_id: &HostId,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let subtitle_label = artifact_row_subtitle(item, local_host_id);
    let title_label = item.title.clone();
    let item_for_row = item.clone();
    let item_for_button = item.clone();

    div()
        .id(("discovered-artifact-row", index))
        .w_full()
        .px_2p5()
        .py_2()
        .rounded_md()
        .cursor_pointer()
        .bg(rgb(colors.bg_panel))
        .border_1()
        .border_color(rgb(colors.border_subtle))
        .hover(move |style| style.bg(rgb(colors.bg_surface_hover)))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, window, cx| {
                cx.stop_propagation();
                shell.open_discovered_artifact(item_for_row.clone(), window, cx);
            }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .child(title_label),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(subtitle_label),
                ),
        )
        .child(
            div()
                .id(("discovered-artifact-open-browser", index))
                .flex_shrink_0()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .cursor_pointer()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .hover(move |style| style.bg(rgb(colors.bg_surface_active)))
                .tooltip(simple_tooltip_builder("Open in Browser", colors))
                .text_xs()
                .text_color(rgb(colors.text_primary))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.open_discovered_artifact(item_for_button.clone(), window, cx);
                    }),
                )
                .child("↗"),
        )
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use owo_mux_core::{
        ArtifactKind, DiscoveredArtifactSource, DiscoveredArtifactTarget, SessionId,
    };

    /// Monotonic counter isolating per-test temporary fixture directories across parallel test threads.
    static NEXT_HOST_TEST_DIR_ID: AtomicU64 = AtomicU64::new(1);

    /// RAII temporary fixture directory removed automatically when a host unit test finishes.
    struct TestFixtureDir {
        /// Absolute path of the created temporary fixture directory.
        path: PathBuf,
    }

    impl TestFixtureDir {
        /// Creates a fresh unique temporary directory prefixed with `prefix` under `std::env::temp_dir()`.
        fn new(prefix: &str) -> Result<Self, std::io::Error> {
            let id = NEXT_HOST_TEST_DIR_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "owo-mux-webview-host-test-{prefix}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path)?;
            Ok(Self { path })
        }
    }

    impl Drop for TestFixtureDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn host_starts_lazy_with_zero_webview_or_server() {
        let host = ArtifactPanelHost::new();
        assert!(!host.is_webview_mounted());
        assert!(!host.is_server_running());
        assert_eq!(host.active_artifact(), None);
        assert_eq!(host.active_url(), None);
        assert_eq!(host.revision(), None);
    }

    #[test]
    fn opening_url_artifact_does_not_spawn_local_server_and_close_resets_state()
    -> Result<(), ArtifactError> {
        let mut host = ArtifactPanelHost::new();
        host.open_user_input("https://localhost:3000/preview")?;

        assert!(!host.is_webview_mounted());
        assert!(!host.is_server_running());
        assert_eq!(host.active_url(), Some("https://localhost:3000/preview"));
        assert_eq!(
            host.active_artifact().map(ResolvedArtifact::kind),
            Some(ArtifactKind::LiveUrl)
        );
        assert_eq!(host.revision(), None);

        host.close();
        assert!(!host.is_webview_mounted());
        assert!(!host.is_server_running());
        assert_eq!(host.active_url(), None);
        assert_eq!(host.active_artifact(), None);
        assert_eq!(host.revision(), None);
        Ok(())
    }

    #[test]
    fn switching_from_sample_wasm_to_url_tears_down_loopback_server()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = TestFixtureDir::new("sample-wasm-switch")?;
        let mut host = ArtifactPanelHost::new();
        host.open_sample_wasm_in_directory(&fixture.path)?;

        assert!(host.is_server_running());
        assert!(!host.is_webview_mounted());
        assert!(host.active_url().is_some_and(
            |url| url.starts_with("http://127.0.0.1:") && url.ends_with("/index.html")
        ));
        assert_eq!(
            host.active_artifact().map(ResolvedArtifact::kind),
            Some(ArtifactKind::WasmModuleDirectory)
        );
        assert_eq!(host.revision(), Some(1));

        host.open_user_input("https://example.com/live")?;
        assert!(!host.is_server_running());
        assert_eq!(host.active_url(), Some("https://example.com/live"));
        assert_eq!(host.revision(), None);

        host.close();
        assert!(!host.is_server_running());
        assert!(!host.is_webview_mounted());
        assert_eq!(host.revision(), None);
        Ok(())
    }

    #[test]
    fn invalid_user_input_returns_exact_error_and_leaves_host_unchanged() {
        let mut host = ArtifactPanelHost::new();
        let result = host.open_user_input("javascript:alert(1)");
        assert_eq!(
            result,
            Err(ArtifactError::UnsupportedUrlScheme {
                scheme: "javascript".into()
            })
        );
        assert!(!host.is_server_running());
        assert!(!host.is_webview_mounted());
        assert_eq!(host.active_artifact(), None);
        assert_eq!(host.active_url(), None);
    }

    #[test]
    fn set_visible_toggles_visibility_without_destroying_active_artifact_or_server()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = TestFixtureDir::new("visibility-preserve")?;
        let mut host = ArtifactPanelHost::new();
        host.open_sample_wasm_in_directory(&fixture.path)?;
        let expected_url = host.active_url().map(str::to_owned);

        assert!(host.is_visible());
        assert!(host.is_server_running());

        host.set_visible(false);
        assert!(!host.is_visible());
        assert!(host.is_server_running());
        assert_eq!(host.active_url(), expected_url.as_deref());
        assert_eq!(
            host.active_artifact().map(ResolvedArtifact::kind),
            Some(ArtifactKind::WasmModuleDirectory)
        );
        assert_eq!(host.revision(), Some(1));

        host.set_visible(true);
        assert!(host.is_visible());
        assert!(host.is_server_running());
        assert_eq!(host.active_url(), expected_url.as_deref());
        assert_eq!(host.revision(), Some(1));

        host.close();
        assert!(!host.is_server_running());
        assert_eq!(host.active_artifact(), None);
        assert_eq!(host.active_url(), None);
        assert_eq!(host.revision(), None);
        Ok(())
    }

    #[test]
    fn invalidate_bounds_clears_cached_webview_bounds_without_dropping_active_artifact()
    -> Result<(), ArtifactError> {
        let mut host = ArtifactPanelHost::new();
        host.open_user_input("https://localhost:3000/preview")?;
        host.synced_bounds = WebViewBounds::from_logical(680.0, 56.0, 680.0, 804.0);
        assert!(host.synced_bounds.is_some());

        host.invalidate_bounds();
        assert_eq!(host.synced_bounds, None);
        assert_eq!(host.active_url(), Some("https://localhost:3000/preview"));
        assert!(host.is_visible());
        Ok(())
    }

    #[test]
    fn host_error_set_and_clear_does_not_mount_webview() {
        let mut host = ArtifactPanelHost::new();
        host.set_error("transient error");
        assert_eq!(host.error_message(), Some("transient error"));
        assert!(!host.show_configure_hosts());
        host.clear_error();
        assert_eq!(host.error_message(), None);
        assert!(!host.show_configure_hosts());
        assert!(!host.is_webview_mounted());
    }

    #[test]
    fn host_opens_single_file_pdf_and_svg_via_loopback_server_never_raw_file_url()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = TestFixtureDir::new("renderable-single-file")?;
        let pdf_path = fixture.path.join("report.pdf");
        fs::write(&pdf_path, b"%PDF-1.7\n")?;

        let mut host = ArtifactPanelHost::new();
        host.open_user_input(&pdf_path.to_string_lossy())?;
        assert!(host.is_server_running());
        assert!(host.active_url().is_some_and(|url| {
            url.starts_with("http://127.0.0.1:") && url.ends_with("/report.pdf")
        }));
        assert_eq!(
            host.active_artifact().map(ResolvedArtifact::badge_label),
            Some("PDF")
        );

        let svg_path = fixture.path.join("diagram.svg");
        fs::write(
            &svg_path,
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>",
        )?;
        host.open_user_input(&svg_path.to_string_lossy())?;
        assert!(host.active_url().is_some_and(|url| {
            url.starts_with("http://127.0.0.1:") && url.ends_with("/diagram.svg")
        }));
        assert_eq!(
            host.active_artifact().map(ResolvedArtifact::badge_label),
            Some("SVG")
        );
        host.close();
        Ok(())
    }

    #[test]
    fn unified_row_subtitle_and_unconfigured_host_error_action() {
        let local_host = HostId::new("local");
        let local_item = DiscoveredArtifact {
            dedup_key: "file:/home/user/report.html".into(),
            session_id: SessionId::new(1),
            host_id: HostId::new("local"),
            is_remote_file: false,
            kind: DiscoveredArtifactKind::Html,
            source: DiscoveredArtifactSource::Text,
            title: "report".into(),
            target: DiscoveredArtifactTarget::FilePath("/home/user/report.html".into()),
            last_seen_seq: 1,
        };
        assert_eq!(
            artifact_row_subtitle(&local_item, &local_host),
            "local \u{00B7} /home/user/report.html"
        );

        let remote_file_item = DiscoveredArtifact {
            dedup_key: "file:~/context/artifacts/owo-mux-audits.html".into(),
            session_id: SessionId::new(1),
            host_id: HostId::new("devbox"),
            is_remote_file: true,
            kind: DiscoveredArtifactKind::Html,
            source: DiscoveredArtifactSource::ArtifactBlock,
            title: "owo-mux \u{2014} Audits".into(),
            target: DiscoveredArtifactTarget::FilePath(
                "~/context/artifacts/owo-mux-audits.html".into(),
            ),
            last_seen_seq: 2,
        };
        assert_eq!(
            artifact_row_subtitle(&remote_file_item, &local_host),
            "devbox \u{00B7} ~/context/artifacts/owo-mux-audits.html"
        );

        let remote_pull_item = DiscoveredArtifact {
            dedup_key: "pull:devbox-hostname:owo-mux-audits".into(),
            session_id: SessionId::new(1),
            host_id: HostId::new("devbox"),
            is_remote_file: true,
            kind: DiscoveredArtifactKind::RemotePull,
            source: DiscoveredArtifactSource::ArtifactBlock,
            title: "owo-mux \u{2014} Audits".into(),
            target: DiscoveredArtifactTarget::RemotePull {
                host: "devbox-hostname".into(),
            },
            last_seen_seq: 3,
        };
        assert_eq!(
            artifact_row_subtitle(&remote_pull_item, &local_host),
            "devbox \u{00B7} ~/context/artifacts/owo-mux-audits.html"
        );

        let untitled_remote_pull = DiscoveredArtifact {
            dedup_key: "pull:devbox".into(),
            session_id: SessionId::new(1),
            host_id: HostId::new("devbox"),
            is_remote_file: true,
            kind: DiscoveredArtifactKind::RemotePull,
            source: DiscoveredArtifactSource::Text,
            title: "Remote artifact (devbox)".into(),
            target: DiscoveredArtifactTarget::RemotePull {
                host: "devbox".into(),
            },
            last_seen_seq: 4,
        };
        assert_eq!(
            artifact_row_subtitle(&untitled_remote_pull, &local_host),
            "devbox \u{00B7} ~/context/artifacts/latest.html"
        );

        let mut host = ArtifactPanelHost::new();
        assert!(!host.show_configure_hosts());

        let unconfigured = RemoteArtifactError::UnconfiguredHost {
            host: "missing-box".into(),
        };
        host.set_remote_error(&unconfigured);
        assert_eq!(
            host.error_message(),
            Some(unconfigured.to_string().as_str())
        );
        assert!(host.show_configure_hosts());

        let not_found = RemoteArtifactError::RemoteNotFound {
            host: "devbox".into(),
            target: "devbox:~/context/artifacts/missing.html".into(),
        };
        host.set_remote_error(&not_found);
        assert_eq!(host.error_message(), Some(not_found.to_string().as_str()));
        assert!(!host.show_configure_hosts());

        host.set_remote_error(&unconfigured);
        assert!(host.show_configure_hosts());
        host.set_error("plain local error");
        assert!(!host.show_configure_hosts());

        host.set_remote_error(&unconfigured);
        host.clear_error();
        assert_eq!(host.error_message(), None);
        assert!(!host.show_configure_hosts());
    }

    #[test]
    fn filter_valid_artifacts_drops_blank_and_dot_only_titles_and_uses_crisp_empty_copy() {
        let make_item = |seq: u64, title: &str| DiscoveredArtifact {
            dedup_key: format!("file:/workspace/report-{seq}.html"),
            session_id: SessionId::new(1),
            host_id: HostId::new("local"),
            is_remote_file: false,
            kind: DiscoveredArtifactKind::Html,
            source: DiscoveredArtifactSource::Text,
            title: title.into(),
            target: DiscoveredArtifactTarget::FilePath(format!("/workspace/report-{seq}.html")),
            last_seen_seq: seq,
        };

        let mixed = vec![
            make_item(5, "Audit Report"),
            make_item(4, ""),
            make_item(3, "   \t "),
            make_item(2, "..."),
            make_item(1, "\u{2026}\u{2026}"),
        ];
        let filtered = filter_valid_artifacts(&mixed);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].title, "Audit Report");

        let only_degenerate = vec![
            make_item(3, ""),
            make_item(2, "......"),
            make_item(1, "\u{2026} \u{00B7} \u{2026}"),
        ];
        assert!(filter_valid_artifacts(&only_degenerate).is_empty());
        assert_eq!(EMPTY_ARTIFACTS_HEADING, "No artifacts");
    }
}
