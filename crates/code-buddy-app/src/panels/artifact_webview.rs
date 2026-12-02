use std::path::{Path, PathBuf};

use code_buddy_core::{
    ArtifactError, ArtifactResolver, CoreError, DiscoveredArtifact, DiscoveredArtifactKind,
    DiscoveredArtifactTarget, HostId, ResolvedArtifact, ThemeColors, WebViewBounds,
    is_allowed_navigation_url, is_safe_openable_url,
};
use gpui::{
    AnyElement, Bounds, Context, FontWeight, MouseButton, Pixels, Window, canvas, div, prelude::*,
    px, rgb,
};
use wry::{NewWindowResponse, WebView, WebViewBuilder};

use crate::artifact_server::{
    ArtifactHotReloadHandle, ArtifactServer, materialize_sample_html_artifact,
    materialize_sample_wasm_artifact,
};
use crate::cockpit_shell::CockpitShell;
use crate::panels::{simple_tooltip_builder, to_wry_rect};

/// Width in logical pixels of the focused text caret inside the inline Artifact URL/path input (1.5 px matches macOS hairline insertion bars at 2x Retina).
const ARTIFACT_INPUT_CARET_WIDTH_PX: f32 = 1.5;
/// Height in logical pixels of the focused text caret inside the inline Artifact URL/path input (13 px aligns with `text_xs` 12 px line height).
const ARTIFACT_INPUT_CARET_HEIGHT_PX: f32 = 13.0;
/// Folder name under `std::env::temp_dir()` for the editable sample Rust → WASM visualization module.
const SAMPLE_WASM_DIRECTORY_NAME: &str = "code-buddy-sample-wasm";
/// Folder name under `std::env::temp_dir()` for the editable sample local HTML/CSS/SVG Artifact.
const SAMPLE_HTML_DIRECTORY_NAME: &str = "code-buddy-sample-html";
/// Maximum logical pixel height of the expandable discovered-artifacts tray rendered strictly above an open `WKWebView`.
const ARTIFACT_LIST_TRAY_MAX_HEIGHT_PX: f32 = 160.0;

/// Active filter scope for the Discovered Artifacts list inside the Artifacts tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ArtifactListScope {
    /// Displays artifacts discovered in the currently active Session.
    #[default]
    ThisSession,
    /// Displays artifacts discovered across all open Sessions ordered newest-first.
    AllSessions,
}

/// Pure-Rust UI state for the Discovered Artifacts list, open-WebView tray, and optional `Auto-open` toggle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct ArtifactListViewState {
    /// Active scope toggle (`This Session` or `All Sessions`).
    pub(crate) scope: ArtifactListScope,
    /// Whether the compact `List (N)` tray above an active `WKWebView` is currently expanded.
    pub(crate) tray_open: bool,
    /// Whether newly discovered `📄 Artifact - <title>` blocks auto-open while the Artifacts tab is visible (defaults `false` for lazy WebKit).
    pub(crate) auto_open: bool,
}

impl ArtifactListViewState {
    /// Switches the active scope between `This Session` and `All Sessions`.
    pub(crate) fn set_scope(&mut self, scope: ArtifactListScope) {
        self.scope = scope;
    }

    /// Toggles the compact tray above an open `WKWebView` and returns the new open state.
    pub(crate) fn toggle_tray(&mut self) -> bool {
        self.tray_open = !self.tray_open;
        self.tray_open
    }

    /// Collapses the compact tray (for example after opening an item in `WKWebView`).
    pub(crate) fn collapse_tray(&mut self) {
        self.tray_open = false;
    }

    /// Toggles automatic opening of newly discovered `📄 Artifact - <title>` blocks and returns the new state.
    pub(crate) fn toggle_auto_open(&mut self) -> bool {
        self.auto_open = !self.auto_open;
        self.auto_open
    }
}

/// Borrowed discovered-artifact slices and UI state passed into `render_artifact_tab_content`.
#[derive(Clone, Copy)]
pub(crate) struct ArtifactListProps<'a> {
    /// Current scope toggle, open-WebView tray, and optional `Auto-open` state.
    pub(crate) view_state: ArtifactListViewState,
    /// Discovered artifacts for the currently active Session ordered newest-first.
    pub(crate) this_session: &'a [DiscoveredArtifact],
    /// Discovered artifacts across all open Sessions ordered newest-first (populated only when `AllSessions` is visible).
    pub(crate) all_sessions: &'a [DiscoveredArtifact],
    /// Exact count of discovered artifacts across all open Sessions.
    pub(crate) all_sessions_count: usize,
    /// Local Host identifier used to show remote Host badges clearly.
    pub(crate) local_host_id: &'a HostId,
    /// Optional non-blocking loading banner displayed while a remote SSH Artifact fetch is in flight.
    pub(crate) loading_status: Option<&'a str>,
}

/// Outcome produced by routing a keystroke to the inline Artifact URL / local path input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArtifactInputAction {
    /// User pressed `Enter` to open the current URL or filesystem path.
    Submit,
    /// User pressed `Esc` to unfocus the input and return typing to the terminal.
    Cancel,
    /// Input text or selection state changed and requires a UI repaint.
    Changed,
    /// Keystroke was absorbed while focused so it never leaks to the terminal PTY.
    Consumed,
}

/// Pure-Rust editing and focus state for the Artifacts tab inline URL / local file path input.
#[derive(Debug, Clone, Default)]
pub(crate) struct ArtifactInputState {
    /// Current single-line URL or filesystem path text in the input field.
    value: String,
    /// Whether this input currently intercepts keyboard events instead of forwarding to the PTY.
    focused: bool,
    /// Whether the entire input text is highlighted (`Cmd+A`) so the next edit replaces it.
    selected_all: bool,
}

impl ArtifactInputState {
    /// Creates an empty, unfocused URL / local path input state.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Returns the current text displayed in the inline input.
    pub(crate) fn value(&self) -> &str {
        &self.value
    }

    /// Returns whether the inline input currently owns keyboard input.
    pub(crate) const fn is_focused(&self) -> bool {
        self.focused
    }

    /// Returns whether the full input text is currently highlighted (`Cmd+A`).
    pub(crate) const fn is_all_selected(&self) -> bool {
        self.selected_all
    }

    /// Focuses the inline input so subsequent typing edits it instead of reaching the PTY.
    pub(crate) fn focus(&mut self) {
        self.focused = true;
        self.selected_all = false;
    }

    /// Unfocuses the inline input and clears any select-all highlight.
    pub(crate) fn blur(&mut self) {
        self.focused = false;
        self.selected_all = false;
    }

    /// Replaces the inline input value (for example after choosing a file or opening via MCP).
    pub(crate) fn set_value(&mut self, text: impl Into<String>) {
        self.value = sanitize_single_line(&text.into());
        self.selected_all = false;
    }

    /// Clears the inline input text and selection highlight.
    pub(crate) fn clear(&mut self) {
        self.value.clear();
        self.selected_all = false;
    }

    /// Pastes sanitized single-line clipboard text into the input, replacing everything if all-selected.
    pub(crate) fn paste(&mut self, text: &str) {
        let cleaned = sanitize_single_line(text);
        if self.selected_all {
            self.value.clear();
            self.selected_all = false;
        }
        self.value.push_str(&cleaned);
    }

    /// Deletes the trailing path segment or word, stripping trailing spaces and `/` delimiters first.
    fn delete_last_word(&mut self) {
        if self.selected_all {
            self.clear();
            return;
        }
        while let Some(ch) = self.value.chars().next_back() {
            if ch.is_whitespace() || ch == '/' {
                self.value.pop();
            } else {
                break;
            }
        }
        while let Some(ch) = self.value.chars().next_back() {
            if ch.is_whitespace() || ch == '/' {
                break;
            }
            self.value.pop();
        }
    }

    /// Handles one keystroke while the input is focused, guaranteeing nothing leaks to the PTY.
    pub(crate) fn handle_key(
        &mut self,
        key: &str,
        key_char: Option<&str>,
        control: bool,
        alt: bool,
        platform: bool,
    ) -> ArtifactInputAction {
        if platform && !control && !alt {
            if key.eq_ignore_ascii_case("a") {
                self.selected_all = !self.value.is_empty();
                return ArtifactInputAction::Changed;
            }
            if key == "backspace" {
                self.clear();
                return ArtifactInputAction::Changed;
            }
            return ArtifactInputAction::Consumed;
        }

        if control && !alt && !platform {
            if key.eq_ignore_ascii_case("u") {
                self.clear();
                return ArtifactInputAction::Changed;
            }
            if key.eq_ignore_ascii_case("w") {
                self.delete_last_word();
                return ArtifactInputAction::Changed;
            }
            return ArtifactInputAction::Consumed;
        }

        if alt && !control && !platform && key == "backspace" {
            self.delete_last_word();
            return ArtifactInputAction::Changed;
        }

        if !control && !alt && !platform {
            match key {
                "enter" => {
                    self.selected_all = false;
                    return ArtifactInputAction::Submit;
                }
                "escape" => {
                    self.blur();
                    return ArtifactInputAction::Cancel;
                }
                "backspace" => {
                    if self.selected_all {
                        self.clear();
                    } else {
                        self.value.pop();
                    }
                    return ArtifactInputAction::Changed;
                }
                "delete" => {
                    if self.selected_all {
                        self.clear();
                        return ArtifactInputAction::Changed;
                    }
                    return ArtifactInputAction::Consumed;
                }
                "space" => {
                    if self.selected_all {
                        self.clear();
                    }
                    self.value.push(' ');
                    return ArtifactInputAction::Changed;
                }
                _ => {}
            }
        }

        if !control
            && !platform
            && let Some(ch) = key_char
            && !ch.is_empty()
            && ch.chars().all(|c| !c.is_control())
        {
            if self.selected_all {
                self.clear();
            }
            self.value.push_str(ch);
            return ArtifactInputAction::Changed;
        }

        ArtifactInputAction::Consumed
    }
}

/// Strips CR, LF, NUL, and other control characters so pasted URLs/paths stay single-line.
fn sanitize_single_line(raw: &str) -> String {
    raw.chars().filter(|ch| !ch.is_control()).collect()
}

/// Lazily-mounted docked `wry` (`WKWebView`) host and loopback asset server manager.
///
/// Field declaration order is load-bearing: `webview` drops before `server` so `WKWebView`
/// detaches its child `NSView` before the local loopback listener shuts down.
pub struct ArtifactPanelHost {
    /// Lazily mounted native `WKWebView` child attached to the GPUI window once an Artifact opens.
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
    /// Latest user-visible load, navigation, or WebKit error banner shown in the Artifacts header.
    error_message: Option<String>,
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
    ///
    /// Hiding immediately calls `webview.set_visible(false)` so the native `NSView` never bleeds
    /// over `Tickets`. Showing invalidates cached bounds so `sync_bounds` updates the frame first
    /// and then calls `webview.set_visible(true)` without a stale-bounds flash.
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
                    self.error_message = Some(format!("failed to {action} WebView: {err}"));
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

    /// Returns the last user-visible error message for the Artifact Panel header.
    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    /// Records an error message without mounting WebKit.
    pub fn set_error(&mut self, message: impl Into<String>) {
        self.error_message = Some(message.into());
    }

    /// Clears any displayed Artifact header error banner without modifying WebKit state.
    pub fn clear_error(&mut self) {
        self.error_message = None;
    }

    /// Returns a thread-safe hot-reload handle when a local/WASM loopback server is active.
    pub fn hot_reload_handle(&self) -> Option<ArtifactHotReloadHandle> {
        self.server.as_ref().map(ArtifactServer::hot_reload_handle)
    }

    /// Parses and opens a user-provided URL or local filesystem path in a single pass.
    pub fn open_user_input(&mut self, raw_input: &str) -> Result<(), ArtifactError> {
        let resolved = ArtifactResolver::resolve_user_input(raw_input)?;
        self.open_artifact(resolved)
            .map_err(|err| ArtifactError::Io {
                context: "open artifact".into(),
                message: err.to_string(),
            })
    }

    /// Materializes (if needed) and opens the built-in Rust → WASM visualization module.
    pub fn open_sample_wasm(&mut self) -> Result<(), CoreError> {
        let directory = sample_artifact_directory(SAMPLE_WASM_DIRECTORY_NAME);
        self.open_sample_wasm_in_directory(&directory)
    }

    /// Materializes (if needed) and opens the built-in sample WASM bundle inside `directory`.
    pub fn open_sample_wasm_in_directory(&mut self, directory: &Path) -> Result<(), CoreError> {
        let resolved = materialize_sample_wasm_artifact(directory)?;
        self.open_artifact(resolved)
    }

    /// Materializes (if needed) and opens the built-in local HTML/CSS/SVG Artifact folder.
    pub fn open_sample_html(&mut self) -> Result<(), CoreError> {
        let directory = sample_artifact_directory(SAMPLE_HTML_DIRECTORY_NAME);
        let resolved = materialize_sample_html_artifact(&directory)?;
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
            self.error_message = Some(message.clone());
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
        self.error_message = None;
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
            self.error_message = Some(message.clone());
            return Err(CoreError::backend("reload artifact webview", message));
        }
        self.error_message = None;
        Ok(())
    }

    /// Applies a hot-reload revision discovered on the background executor and reloads `WKWebView`.
    pub fn apply_hot_reload(&mut self, new_revision: u64) {
        self.revision = Some(new_revision);
        if let Some(webview) = &self.webview {
            if let Err(err) = webview.reload() {
                self.error_message = Some(format!("hot-reload failed: {err}"));
            } else {
                self.error_message = None;
            }
        } else {
            self.error_message = None;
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
        self.error_message = None;
    }

    /// Lazily mounts or resizes the child `wry::WebView` to match GPUI's non-overlapping leaf rect.
    ///
    /// Returns `true` when visible UI state (mounted status or error banner) changed so the caller
    /// can schedule a GPUI redraw via `cx.notify()`.
    pub fn sync_bounds(&mut self, bounds: Bounds<Pixels>, window: &mut Window) -> bool {
        if !self.desired_visible {
            let previous_error = self.error_message.clone();
            self.set_mounted_webview_visible(false);
            return self.error_message != previous_error;
        }

        let Some(url) = self.active_url.clone() else {
            let was_mounted = self.webview.take().is_some();
            self.synced_bounds = None;
            return was_mounted;
        };

        let previous_error = self.error_message.clone();
        let Some(logical_bounds) = WebViewBounds::from_logical(
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
        ) else {
            self.set_mounted_webview_visible(false);
            return self.error_message != previous_error;
        };

        let wry_rect = to_wry_rect(logical_bounds);

        if self.webview.is_none() {
            if self.failed_mount_url.as_deref() == Some(url.as_str()) {
                return false;
            }
            match WebViewBuilder::new()
                .with_url(&url)
                .with_bounds(wry_rect)
                .with_visible(true)
                .with_navigation_handler(|destination| is_allowed_navigation_url(&destination))
                .with_new_window_req_handler(|_destination, _features| NewWindowResponse::Deny)
                .build_as_child(window)
            {
                Ok(webview) => {
                    self.webview = Some(webview);
                    self.webview_hidden = false;
                    self.synced_bounds = Some(logical_bounds);
                    self.failed_mount_url = None;
                    self.error_message = None;
                    return true;
                }
                Err(err) => {
                    self.failed_mount_url = Some(url);
                    self.error_message = Some(format!("failed to mount WKWebView: {err}"));
                    return self.error_message != previous_error;
                }
            }
        }

        if let Some(webview) = &self.webview
            && self.synced_bounds != Some(logical_bounds)
        {
            match webview.set_bounds(wry_rect) {
                Ok(()) => {
                    self.synced_bounds = Some(logical_bounds);
                }
                Err(err) => {
                    self.error_message = Some(format!("failed to sync WebView bounds: {err}"));
                }
            }
        }
        self.set_mounted_webview_visible(true);

        self.error_message != previous_error
    }
}

impl Default for ArtifactPanelHost {
    fn default() -> Self {
        Self::new()
    }
}

/// Renders the Artifacts tab body inside the unified right-hand drawer.
///
/// All GPUI header controls (status row, inline URL/path input, file picker, and quick actions)
/// live strictly above the `WKWebView` leaf canvas so GPUI chrome never overlaps native AppKit
/// `WKWebView` bounds.
pub(crate) fn render_artifact_tab_content(
    host: &ArtifactPanelHost,
    input: &ArtifactInputState,
    list: ArtifactListProps<'_>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let active_artifact = host.active_artifact();
    let badge_text = active_artifact.map_or("Idle", ResolvedArtifact::badge_label);
    let title_text = host
        .custom_title()
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            active_artifact.map_or_else(
                || "No Artifact loaded".to_string(),
                ResolvedArtifact::display_label,
            )
        });
    let revision_text = host.revision().map(|revision| format!("rev {revision}"));
    let has_active_artifact = active_artifact.is_some();
    let loading_banner = list.loading_status.map(ToOwned::to_owned);
    let error_banner = host.error_message().map(ToOwned::to_owned);
    let auto_open_enabled = list.view_state.auto_open;
    let input_focused = input.is_focused();
    let input_selected_all = input.is_all_selected();
    let input_value = input.value().to_string();
    let input_is_empty = input_value.is_empty();
    let list_toggle_count = match list.view_state.scope {
        ArtifactListScope::ThisSession => list.this_session.len(),
        ArtifactListScope::AllSessions => list.all_sessions_count,
    };
    let tray_open = has_active_artifact && list.view_state.tray_open;
    let shell_entity = cx.entity().clone();

    let webview_slot = canvas(
        move |bounds, window, cx| {
            shell_entity.update(cx, |shell, cx| {
                shell.sync_artifact_webview_bounds(bounds, window, cx);
            });
        },
        |_bounds, (), _window, _cx| {},
    )
    .size_full();

    div()
        .id("docked-artifact-panel")
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .flex()
        .flex_col()
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_2()
                .px_3()
                .py_2p5()
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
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
                                        .bg(rgb(colors.bg_surface_active))
                                        .border_1()
                                        .border_color(rgb(colors.border_accent))
                                        .text_xs()
                                        .text_color(rgb(colors.text_primary))
                                        .child(badge_text),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(colors.text_primary))
                                        .child(title_text),
                                )
                                .when_some(revision_text, |el, revision_label| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(rgb(colors.status_running))
                                            .child(revision_label),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_1()
                                .when(has_active_artifact, |el| {
                                    el.child(artifact_toolbar_button(
                                        "artifact-list-toggle-button",
                                        format!("List ({list_toggle_count})"),
                                        tray_open,
                                        colors.text_primary,
                                        colors,
                                        cx.listener(|shell, _, _window, cx| {
                                            cx.stop_propagation();
                                            shell.toggle_artifact_list_tray(cx);
                                        }),
                                    ))
                                })
                                .child(artifact_toolbar_button(
                                    "artifact-reload-button",
                                    "Reload",
                                    false,
                                    colors.text_primary,
                                    colors,
                                    cx.listener(|shell, _, _window, cx| {
                                        cx.stop_propagation();
                                        shell.reload_artifact_panel(cx);
                                    }),
                                ))
                                .child(artifact_toolbar_button(
                                    "artifact-close-button",
                                    "Close",
                                    false,
                                    colors.text_secondary,
                                    colors,
                                    cx.listener(|shell, _, window, cx| {
                                        cx.stop_propagation();
                                        shell.close_artifact_panel(window, cx);
                                    }),
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .id("artifact-url-input")
                                .flex_1()
                                .min_w_0()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_text()
                                .bg(rgb(colors.bg_window))
                                .border_1()
                                .border_color(if input_focused {
                                    rgb(colors.border_accent)
                                } else {
                                    rgb(colors.border_subtle)
                                })
                                .flex()
                                .items_center()
                                .overflow_hidden()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, window, cx| {
                                        cx.stop_propagation();
                                        shell.focus_artifact_input(window, cx);
                                    }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .overflow_hidden()
                                        .when(input_focused && input_is_empty, |el| {
                                            el.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .mr_0p5()
                                                    .w(px(ARTIFACT_INPUT_CARET_WIDTH_PX))
                                                    .h(px(ARTIFACT_INPUT_CARET_HEIGHT_PX))
                                                    .bg(rgb(colors.border_accent)),
                                            )
                                        })
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_xs()
                                                .when(input_selected_all, |el| {
                                                    el.px_0p5()
                                                        .rounded_sm()
                                                        .bg(rgb(colors.accent_primary))
                                                })
                                                .text_color(if input_is_empty {
                                                    rgb(colors.text_muted)
                                                } else {
                                                    rgb(colors.text_primary)
                                                })
                                                .child(if input_is_empty {
                                                    "https://... or /path/to/index.html".to_string()
                                                } else {
                                                    input_value
                                                }),
                                        )
                                        .when(
                                            input_focused && !input_is_empty && !input_selected_all,
                                            |el| {
                                                el.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .ml_0p5()
                                                        .w(px(ARTIFACT_INPUT_CARET_WIDTH_PX))
                                                        .h(px(ARTIFACT_INPUT_CARET_HEIGHT_PX))
                                                        .bg(rgb(colors.border_accent)),
                                                )
                                            },
                                        ),
                                ),
                        )
                        .child(artifact_toolbar_button(
                            "artifact-url-submit",
                            "Open",
                            true,
                            colors.text_primary,
                            colors,
                            cx.listener(|shell, _, window, cx| {
                                cx.stop_propagation();
                                shell.submit_artifact_input(window, cx);
                            }),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap_1p5()
                        .child(artifact_toolbar_button(
                            "artifact-open-file-picker",
                            "Open File",
                            false,
                            colors.text_primary,
                            colors,
                            cx.listener(|shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.prompt_open_artifact_file(cx);
                            }),
                        ))
                        .child(artifact_toolbar_button(
                            "artifact-open-clipboard",
                            "Paste",
                            false,
                            colors.text_primary,
                            colors,
                            cx.listener(|shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.open_clipboard_artifact(cx);
                            }),
                        ))
                        .child(artifact_toolbar_button(
                            "artifact-open-sample-html",
                            "Sample HTML",
                            false,
                            colors.text_primary,
                            colors,
                            cx.listener(|shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.open_sample_html_artifact(cx);
                            }),
                        ))
                        .child(artifact_toolbar_button(
                            "artifact-open-sample-wasm",
                            "Sample WASM",
                            false,
                            colors.text_primary,
                            colors,
                            cx.listener(|shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.open_sample_wasm_artifact(cx);
                            }),
                        ))
                        .child(
                            div()
                                .id("artifact-auto-open-toggle")
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .bg(if auto_open_enabled {
                                    rgb(colors.bg_surface_active)
                                } else {
                                    rgb(colors.bg_surface)
                                })
                                .border_1()
                                .border_color(if auto_open_enabled {
                                    rgb(colors.border_accent)
                                } else {
                                    rgb(colors.border_subtle)
                                })
                                .hover(move |style| style.bg(rgb(colors.bg_surface_hover)))
                                .tooltip(simple_tooltip_builder(
                                    if auto_open_enabled {
                                        "Auto-open enabled: new 📄 Artifact blocks open automatically while this tab is visible (without stealing terminal focus)"
                                    } else {
                                        "Auto-open off (lazy WebKit): enable to auto-open new 📄 Artifact blocks while this tab is visible"
                                    },
                                    colors,
                                ))
                                .text_xs()
                                .font_weight(if auto_open_enabled {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if auto_open_enabled {
                                    rgb(colors.text_primary)
                                } else {
                                    rgb(colors.text_secondary)
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        cx.stop_propagation();
                                        shell.toggle_artifact_auto_open(cx);
                                    }),
                                )
                                .child(if auto_open_enabled {
                                    "Auto-open: On"
                                } else {
                                    "Auto-open"
                                }),
                        ),
                )
                .when_some(loading_banner, |el, message| {
                    el.child(
                        div()
                            .id("artifact-remote-loading-banner")
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .bg(rgb(colors.bg_surface_active))
                            .border_1()
                            .border_color(rgb(colors.border_accent))
                            .text_xs()
                            .truncate()
                            .text_color(rgb(colors.text_primary))
                            .child(message),
                    )
                })
                .when_some(error_banner, |el, message| {
                    el.child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .bg(rgb(colors.status_error))
                            .text_xs()
                            .text_color(rgb(colors.bg_window))
                            .child(message),
                    )
                }),
        )
        .when(tray_open, |el| {
            el.child(render_discovered_artifact_panel(list, true, colors, cx))
        })
        .child(if has_active_artifact {
            div()
                .flex_1()
                .w_full()
                .min_h_0()
                .bg(rgb(colors.bg_window))
                .child(webview_slot)
                .into_any_element()
        } else {
            render_discovered_artifact_panel(list, false, colors, cx).into_any_element()
        })
}

/// Renders either the bounded `max_h(160px)` tray above an open `WKWebView` or the full-height unmounted list (`RULE-027`).
fn render_discovered_artifact_panel(
    list: ArtifactListProps<'_>,
    compact_tray: bool,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let visible_items = visible_artifacts_for_scope(list);
    let show_host_badge = list.view_state.scope == ArtifactListScope::AllSessions;
    let panel_id = if compact_tray {
        "artifact-discovered-tray"
    } else {
        "artifact-discovered-full-list"
    };
    let scroll_id = if compact_tray {
        "artifact-discovered-tray-scroll"
    } else {
        "artifact-discovered-full-scroll"
    };

    div()
        .id(panel_id)
        .w_full()
        .bg(rgb(colors.bg_window))
        .flex()
        .flex_col()
        .when(compact_tray, |el| {
            el.flex_shrink_0()
                .max_h(px(ARTIFACT_LIST_TRAY_MAX_HEIGHT_PX))
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
        })
        .when(!compact_tray, |el| el.flex_1().min_h_0())
        .child(render_discovered_scope_bar(
            list.view_state.scope,
            list.this_session.len(),
            list.all_sessions_count,
            !visible_items.is_empty(),
            colors,
            cx,
        ))
        .child(render_discovered_items_scroll_region(
            scroll_id,
            visible_items,
            show_host_badge,
            list.local_host_id,
            compact_tray,
            colors,
            cx,
        ))
}

/// Selects the active slice of discovered artifacts matching `list.view_state.scope`.
fn visible_artifacts_for_scope(list: ArtifactListProps<'_>) -> &[DiscoveredArtifact] {
    match list.view_state.scope {
        ArtifactListScope::ThisSession => list.this_session,
        ArtifactListScope::AllSessions => list.all_sessions,
    }
}

/// Renders the `This Session (N) | All Sessions (M)` scope toggle bar and right-aligned `Clear` action.
fn render_discovered_scope_bar(
    scope: ArtifactListScope,
    this_session_count: usize,
    all_sessions_count: usize,
    can_clear: bool,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let this_active = scope == ArtifactListScope::ThisSession;
    let all_active = scope == ArtifactListScope::AllSessions;

    div()
        .flex_shrink_0()
        .px_3()
        .py_1p5()
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .bg(rgb(colors.bg_panel))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(artifact_scope_pill(
                    "artifact-scope-this-session",
                    format!("This Session ({this_session_count})"),
                    this_active,
                    colors,
                    cx.listener(|shell, _, _window, cx| {
                        cx.stop_propagation();
                        shell.set_artifact_list_scope(ArtifactListScope::ThisSession, cx);
                    }),
                ))
                .child(artifact_scope_pill(
                    "artifact-scope-all-sessions",
                    format!("All Sessions ({all_sessions_count})"),
                    all_active,
                    colors,
                    cx.listener(|shell, _, _window, cx| {
                        cx.stop_propagation();
                        shell.set_artifact_list_scope(ArtifactListScope::AllSessions, cx);
                    }),
                )),
        )
        .when(can_clear, |el| {
            el.child(artifact_toolbar_button(
                "artifact-discovered-clear",
                "Clear",
                false,
                colors.text_muted,
                colors,
                cx.listener(|shell, _, _window, cx| {
                    cx.stop_propagation();
                    shell.clear_discovered_artifacts(cx);
                }),
            ))
        })
}

/// Renders a compact scope toggle pill inside the Discovered Artifacts header bar.
fn artifact_scope_pill(
    id: &'static str,
    label: String,
    active: bool,
    colors: ThemeColors,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_2()
        .py_0p5()
        .rounded_sm()
        .cursor_pointer()
        .bg(if active {
            rgb(colors.bg_surface_active)
        } else {
            rgb(colors.bg_window)
        })
        .border_1()
        .border_color(if active {
            rgb(colors.border_accent)
        } else {
            rgb(colors.border_subtle)
        })
        .hover(move |style| style.bg(rgb(colors.bg_surface_hover)))
        .text_xs()
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(if active {
            rgb(colors.text_primary)
        } else {
            rgb(colors.text_secondary)
        })
        .on_mouse_down(MouseButton::Left, on_click)
        .child(label)
}

/// Renders the scrollable list of discovered artifacts or an informative empty state.
fn render_discovered_items_scroll_region(
    id: &'static str,
    items: &[DiscoveredArtifact],
    show_host_badge: bool,
    local_host_id: &HostId,
    compact_tray: bool,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    if items.is_empty() {
        return div()
            .id(id)
            .flex_1()
            .w_full()
            .min_h_0()
            .px_4()
            .py_4()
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
                    .child(if compact_tray {
                        "No discovered artifacts in this scope"
                    } else {
                        "No discovered artifacts yet (WebKit unmounted)"
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child(
                        "URLs, OSC 8 links, artifact.sh blocks, and .html/.svg/image/.pdf paths appear here automatically.",
                    ),
            )
            .into_any_element();
    }

    let rows: Vec<AnyElement> = items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            render_discovered_artifact_row(idx, item, show_host_badge, local_host_id, colors, cx)
                .into_any_element()
        })
        .collect();

    div()
        .id(id)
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

/// Renders one clickable discovered-artifact row with kind badge, optional Host badge, title, muted target, and external `↗` action (`RULE-027`).
fn render_discovered_artifact_row(
    index: usize,
    item: &DiscoveredArtifact,
    show_host_badge: bool,
    local_host_id: &HostId,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let kind_color = match item.kind {
        DiscoveredArtifactKind::Url => colors.accent_primary,
        DiscoveredArtifactKind::Html => colors.status_running,
        DiscoveredArtifactKind::Svg | DiscoveredArtifactKind::Image => colors.context_warn,
        DiscoveredArtifactKind::Pdf => colors.status_attention,
        DiscoveredArtifactKind::RemotePull => colors.border_accent,
    };
    let host_badge = if item.is_remote_file || (show_host_badge && &item.host_id != local_host_id) {
        Some(item.host_id.as_str().to_string())
    } else {
        None
    };
    let external_url = match &item.target {
        DiscoveredArtifactTarget::Url(url) if is_safe_openable_url(url) => Some(url.clone()),
        _ => None,
    };
    let target_label = item.target.display_target();
    let title_label = item.title.clone();
    let item_for_click = item.clone();

    div()
        .id(("discovered-artifact-row", index))
        .w_full()
        .px_2()
        .py_1p5()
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
                shell.open_discovered_artifact(item_for_click.clone(), window, cx);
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
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .min_w_0()
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(colors.bg_surface_active))
                                .border_1()
                                .border_color(rgb(kind_color))
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .child(item.kind.badge_label()),
                        )
                        .when_some(host_badge, |el, host_label| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .px_1()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(rgb(colors.bg_surface))
                                    .border_1()
                                    .border_color(rgb(colors.border_subtle))
                                    .text_xs()
                                    .text_color(rgb(colors.text_secondary))
                                    .child(host_label),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text_primary))
                                .child(title_label),
                        ),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(target_label),
                ),
        )
        .when_some(external_url, |el, url| {
            el.child(
                div()
                    .id(("discovered-artifact-external", index))
                    .flex_shrink_0()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .hover(move |style| style.bg(rgb(colors.bg_surface_active)))
                    .text_xs()
                    .text_color(rgb(colors.text_secondary))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        cx.open_url(&url);
                    })
                    .child("↗"),
            )
        })
}

/// Renders a compact toolbar button inside the Artifacts header with primary or subtle surface styling.
fn artifact_toolbar_button(
    id: &'static str,
    label: impl Into<gpui::SharedString>,
    primary: bool,
    text_color: u32,
    colors: ThemeColors,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let label = label.into();
    let background = if primary {
        colors.accent_primary
    } else {
        colors.bg_surface
    };
    let hover_background = if primary {
        colors.accent_primary_hover
    } else {
        colors.bg_surface_hover
    };

    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .bg(rgb(background))
        .when(!primary, |el| {
            el.border_1().border_color(rgb(colors.border_subtle))
        })
        .hover(move |style| style.bg(rgb(hover_background)))
        .text_xs()
        .text_color(rgb(text_color))
        .on_mouse_down(MouseButton::Left, on_click)
        .child(label)
}

/// Resolves the temporary directory path used to materialize a built-in sample Artifact bundle.
fn sample_artifact_directory(folder_name: &str) -> PathBuf {
    std::env::temp_dir().join(folder_name)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use code_buddy_core::ArtifactKind;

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
                "code-buddy-webview-host-test-{prefix}-{}-{id}",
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
    fn artifact_input_state_handles_typing_submit_escape_paste_and_select_all_without_leaking() {
        let mut input = ArtifactInputState::new();
        assert!(!input.is_focused());
        assert_eq!(input.value(), "");

        input.focus();
        assert!(input.is_focused());

        assert_eq!(
            input.handle_key("h", Some("h"), false, false, false),
            ArtifactInputAction::Changed
        );
        assert_eq!(
            input.handle_key("i", Some("i"), false, false, false),
            ArtifactInputAction::Changed
        );
        assert_eq!(
            input.handle_key("space", Some(" "), false, false, false),
            ArtifactInputAction::Changed
        );
        assert_eq!(
            input.handle_key("backspace", None, false, false, false),
            ArtifactInputAction::Changed
        );
        assert_eq!(input.value(), "hi");

        assert_eq!(
            input.handle_key("a", Some("a"), false, false, true),
            ArtifactInputAction::Changed
        );
        assert!(input.is_all_selected());
        input.paste("https://example.com\r\n/demo");
        assert_eq!(input.value(), "https://example.com/demo");
        assert!(!input.is_all_selected());

        assert_eq!(
            input.handle_key("tab", None, false, false, false),
            ArtifactInputAction::Consumed
        );
        assert_eq!(
            input.handle_key("enter", None, false, false, false),
            ArtifactInputAction::Submit
        );

        assert_eq!(
            input.handle_key("u", Some("u"), true, false, false),
            ArtifactInputAction::Changed
        );
        assert_eq!(input.value(), "");

        assert_eq!(
            input.handle_key("n", Some("~"), false, true, false),
            ArtifactInputAction::Changed
        );
        assert_eq!(input.value(), "~");

        input.paste("/demo/site/index.html");
        assert_eq!(
            input.handle_key("w", Some("w"), true, false, false),
            ArtifactInputAction::Changed
        );
        assert_eq!(input.value(), "~/demo/site/");
        assert_eq!(
            input.handle_key("backspace", None, false, true, false),
            ArtifactInputAction::Changed
        );
        assert_eq!(input.value(), "~/demo/");

        assert_eq!(
            input.handle_key("backspace", None, false, false, true),
            ArtifactInputAction::Changed
        );
        assert_eq!(input.value(), "");

        assert_eq!(
            input.handle_key("escape", None, false, false, false),
            ArtifactInputAction::Cancel
        );
        assert!(!input.is_focused());
    }

    #[test]
    fn artifact_list_view_state_defaults_auto_open_off_and_toggles_scope_tray_and_auto_open() {
        let mut view = ArtifactListViewState::default();
        assert_eq!(view.scope, ArtifactListScope::ThisSession);
        assert!(!view.tray_open);
        assert!(!view.auto_open);

        assert!(view.toggle_tray());
        assert!(view.tray_open);
        view.set_scope(ArtifactListScope::AllSessions);
        assert_eq!(view.scope, ArtifactListScope::AllSessions);
        view.collapse_tray();
        assert!(!view.tray_open);

        assert!(view.toggle_auto_open());
        assert!(view.auto_open);
        assert!(!view.toggle_auto_open());
        assert!(!view.auto_open);

        let mut host = ArtifactPanelHost::new();
        host.set_error("transient error");
        assert_eq!(host.error_message(), Some("transient error"));
        host.clear_error();
        assert_eq!(host.error_message(), None);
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
}
