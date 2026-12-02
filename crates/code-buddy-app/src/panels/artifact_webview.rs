use std::path::{Path, PathBuf};

use code_buddy_core::{
    ArtifactError, ArtifactResolver, CoreError, ResolvedArtifact, ThemeColors, WebViewBounds,
    is_allowed_navigation_url,
};
use gpui::{Bounds, Context, MouseButton, Pixels, Window, canvas, div, prelude::*, px, rgb};
use wry::{NewWindowResponse, WebView, WebViewBuilder};

use crate::artifact_server::{
    ArtifactHotReloadHandle, ArtifactServer, materialize_sample_html_artifact,
    materialize_sample_wasm_artifact,
};
use crate::cockpit_shell::CockpitShell;
use crate::panels::to_wry_rect;

/// Width in logical pixels of the focused text caret inside the inline Artifact URL/path input (1.5 px matches macOS hairline insertion bars at 2x Retina).
const ARTIFACT_INPUT_CARET_WIDTH_PX: f32 = 1.5;
/// Height in logical pixels of the focused text caret inside the inline Artifact URL/path input (13 px aligns with `text_xs` 12 px line height).
const ARTIFACT_INPUT_CARET_HEIGHT_PX: f32 = 13.0;
/// Folder name under `std::env::temp_dir()` for the editable sample Rust → WASM visualization module.
const SAMPLE_WASM_DIRECTORY_NAME: &str = "code-buddy-sample-wasm";
/// Folder name under `std::env::temp_dir()` for the editable sample local HTML/CSS/SVG Artifact.
const SAMPLE_HTML_DIRECTORY_NAME: &str = "code-buddy-sample-html";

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
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let active_artifact = host.active_artifact();
    let badge_text = active_artifact.map_or("Idle", |artifact| artifact.kind().badge_label());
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
    let error_banner = host.error_message().map(ToOwned::to_owned);
    let input_focused = input.is_focused();
    let input_selected_all = input.is_all_selected();
    let input_value = input.value().to_string();
    let input_is_empty = input_value.is_empty();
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
                        )),
                )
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
        .child(if has_active_artifact {
            div()
                .flex_1()
                .w_full()
                .min_h_0()
                .bg(rgb(colors.bg_window))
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
                .bg(rgb(colors.bg_window))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .child("WebKit unmounted"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(
                            "Enter an http(s) URL or local path above, pick a file/folder with Open File, or try Sample HTML / Sample WASM.",
                        ),
                )
        })
}

/// Renders a compact toolbar button inside the Artifacts header with primary or subtle surface styling.
fn artifact_toolbar_button(
    id: &'static str,
    label: &'static str,
    primary: bool,
    text_color: u32,
    colors: ThemeColors,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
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
}
