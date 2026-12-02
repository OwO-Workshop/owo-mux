use std::path::PathBuf;

use code_buddy_core::{AmbientPreset, AmbientSliverState, CoreError, ThemeColors, WebViewBounds};
use gpui::{
    Bounds, Context, FontWeight, MouseButton, Pixels, Window, canvas, div, prelude::*, px, rgb,
};
use wry::{NewWindowResponse, WebView, WebViewBuilder};

use crate::artifact_server::{ArtifactServer, materialize_ambient_wasm_artifact};
use crate::cockpit_shell::CockpitShell;
use crate::panels::to_wry_rect;
use crate::theme;

/// Relative path under `$HOME` where the built-in ambient WASM asset bundle is materialized on macOS.
const AMBIENT_CACHE_RELATIVE_DIR: &str = "Library/Caches/code-buddy/ambient-wasm";
/// Fallback folder name under `std::env::temp_dir()` when `$HOME` is unset.
const AMBIENT_TEMP_DIR_NAME: &str = "code-buddy-ambient-wasm";
/// Fixed minimum width in logical pixels of the preset name pill inside the sliver control strip (108 px fits "Breathing Moiré" without jittering controls).
const PRESET_PILL_MIN_WIDTH_PX: f32 = 108.0;

/// Compact state passed into the Left Sidebar footer to render the ambient sliver toggle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AmbientFooterProps {
    /// Whether the top-middle ambient visualization sliver is currently visible.
    pub(crate) visible: bool,
    /// Currently selected slow ambient preset.
    pub(crate) preset: AmbientPreset,
}

/// Lazily-mounted native `wry` (`WKWebView`) host and loopback server manager for the top-middle ambient sliver.
///
/// Field declaration order is load-bearing: `webview` drops before `server` so `WKWebView`
/// detaches its child `NSView` before the local loopback listener shuts down.
pub struct AmbientSliverHost {
    /// Mounted native child `WKWebView`, present only while visible and built into valid bounds.
    webview: Option<WebView>,
    /// Ephemeral loopback HTTP server serving the materialized ambient WASM bundle while visible.
    server: Option<ArtifactServer>,
    /// Pure-Rust visibility and preset selection persisted to `ambient.json`.
    state: AmbientSliverState,
    /// Mirrors whether the parent GPUI window is active so the animation pauses on blur.
    window_is_active: bool,
    /// Bound `http://127.0.0.1:<port>` origin enforced by the `WKWebView` navigation filter.
    active_origin: Option<String>,
    /// Entry URL including `preset` and `paused` query flags synced with `state` and `window_is_active`.
    active_url: Option<String>,
    /// Last logical bounds successfully applied to `webview` to avoid redundant AppKit frame updates.
    synced_bounds: Option<WebViewBounds>,
    /// Latches mount/server failure so layout passes do not retry-loop until visibility toggles again.
    mount_failed: bool,
    /// Tracks whether the mounted `WKWebView` was explicitly hidden during degenerate zero-size bounds or modal occlusion.
    webview_hidden: bool,
    /// Tracks whether a full-window modal overlay is occluding this native `WKWebView` non-destructively.
    occluded: bool,
    /// Most recent non-fatal error surfaced inline when the `WKWebView` is not mounted.
    error_message: Option<String>,
    /// Directory where `index.html`, `ambient.js`, and `module.wasm` are materialized before serving.
    bundle_directory: PathBuf,
}

impl AmbientSliverHost {
    /// Creates an idle ambient sliver host with zero WebKit instances and no loopback server thread.
    pub fn new(initial_state: AmbientSliverState, window_is_active: bool) -> Self {
        Self::with_bundle_directory(
            initial_state,
            window_is_active,
            default_ambient_bundle_directory(),
        )
    }

    /// Creates an ambient sliver host targeting an explicit asset materialization directory.
    pub fn with_bundle_directory(
        initial_state: AmbientSliverState,
        window_is_active: bool,
        bundle_directory: PathBuf,
    ) -> Self {
        Self {
            webview: None,
            server: None,
            state: initial_state,
            window_is_active,
            active_origin: None,
            active_url: None,
            synced_bounds: None,
            mount_failed: false,
            webview_hidden: false,
            occluded: false,
            error_message: None,
            bundle_directory,
        }
    }

    /// Returns the current visibility and preset state snapshot.
    pub const fn state(&self) -> AmbientSliverState {
        self.state
    }

    /// Returns whether the top-middle ambient sliver is toggled visible.
    pub const fn is_visible(&self) -> bool {
        self.state.is_visible()
    }

    /// Returns whether a full-window modal overlay is currently occluding the ambient `WKWebView`.
    pub const fn is_occluded(&self) -> bool {
        self.occluded
    }

    /// Returns the currently selected ambient preset.
    pub const fn preset(&self) -> AmbientPreset {
        self.state.preset()
    }

    /// Returns the active loopback URL for the mounted ambient WASM page, if any.
    #[cfg(test)]
    pub fn active_url(&self) -> Option<&str> {
        self.active_url.as_deref()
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

    /// Returns the latest non-fatal error surfaced while mounting or syncing the sliver.
    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    /// Toggles sliver visibility, tearing down WebKit and loopback server immediately when hidden.
    pub fn toggle_visible(&mut self) -> Result<bool, CoreError> {
        let next_visible = !self.state.is_visible();
        self.set_visible(next_visible)?;
        Ok(next_visible)
    }

    /// Explicitly shows or hides the ambient sliver.
    ///
    /// Starting the loopback asset server runs before flipping `state.visible` so a startup
    /// failure leaves visibility unchanged (`PROG-064`). Hiding immediately hides and drops
    /// `WKWebView` plus `ArtifactServer` so zero WebKit memory, CPU, or AppKit bleed-through
    /// remains while the sliver is off.
    pub fn set_visible(&mut self, visible: bool) -> Result<(), CoreError> {
        if visible {
            self.ensure_server_started()?;
            self.state.set_visible(true);
            self.synced_bounds = None;
            self.mount_failed = false;
            self.refresh_active_url();
            Ok(())
        } else {
            self.state.set_visible(false);
            self.close_runtime();
            Ok(())
        }
    }

    /// Switches the active preset at runtime without reloading `WKWebView`.
    ///
    /// Writes `window.__codeBuddyAmbientPending` before calling `window.__codeBuddyAmbient` because
    /// `wry` flushes queued `evaluate_script` calls on `didCommitNavigation` before deferred ES
    /// module scripts execute.
    pub fn set_preset(&mut self, preset: AmbientPreset) {
        self.state.set_preset(preset);
        self.refresh_active_url();
        if let Some(webview) = &self.webview {
            let preset_id = preset.id();
            let script = format!(
                "window.__codeBuddyAmbientPending = Object.assign(window.__codeBuddyAmbientPending || {{}}, {{ preset: {preset_id} }}); if (window.__codeBuddyAmbient) window.__codeBuddyAmbient.setPreset({preset_id});"
            );
            if let Err(err) = webview.evaluate_script(&script) {
                self.error_message = Some(format!("failed to switch ambient preset: {err}"));
            } else {
                self.error_message = None;
            }
        }
    }

    /// Cycles forward to the next ambient preset and returns it.
    pub fn next_preset(&mut self) -> AmbientPreset {
        let next = self.state.next_preset();
        self.set_preset(next);
        next
    }

    /// Cycles backward to the previous ambient preset and returns it.
    pub fn prev_preset(&mut self) -> AmbientPreset {
        let prev = self.state.prev_preset();
        self.set_preset(prev);
        prev
    }

    /// Pauses or resumes the ambient WASM animation loop when the GPUI window loses or regains focus.
    pub fn set_window_active(&mut self, active: bool) {
        if self.window_is_active == active {
            return;
        }
        self.window_is_active = active;
        self.refresh_active_url();
        self.sync_webview_pause_script();
    }

    /// Non-destructively hides or restores the ambient `WKWebView` and pauses/resumes WASM while a modal overlay is open.
    ///
    /// Preserves `state.visible`, `ArtifactServer`, and any mounted `WKWebView` instance so dismissing
    /// the modal restores the sliver immediately with zero reload or state loss.
    pub fn set_occluded(&mut self, occluded: bool) {
        if self.occluded == occluded {
            return;
        }
        self.occluded = occluded;
        self.refresh_active_url();
        self.sync_webview_pause_script();
        if occluded {
            self.set_mounted_webview_visible(false);
        } else {
            self.synced_bounds = None;
        }
    }

    /// Clears cached synced `WKWebView` bounds so the next layout pass forces a fresh AppKit frame update without tearing down the runtime.
    pub fn invalidate_bounds(&mut self) {
        self.synced_bounds = None;
    }

    /// Tears down `WKWebView` and `ArtifactServer` cleanly while retaining persisted preset/visibility flags.
    pub fn close_runtime(&mut self) {
        if let Some(webview) = &self.webview
            && let Err(err) = webview.set_visible(false)
        {
            eprintln!("code-buddy failed to hide ambient WebView before close: {err}");
        }
        self.webview = None;
        self.server = None;
        self.active_origin = None;
        self.active_url = None;
        self.synced_bounds = None;
        self.mount_failed = false;
        self.webview_hidden = false;
        self.error_message = None;
    }

    /// Lazily mounts or resizes the child `wry::WebView` to match GPUI's non-overlapping sliver leaf rect.
    ///
    /// Builds with `.with_focused(false)` so mounting a persisted visible sliver never steals macOS
    /// foreground activation. Returns `true` when visible UI state (mount status or error message)
    /// changed and needs `cx.notify()`.
    pub fn sync_bounds(&mut self, bounds: Bounds<Pixels>, window: &mut Window) -> bool {
        if !self.state.is_visible() {
            let had_runtime = self.webview.is_some() || self.server.is_some();
            self.close_runtime();
            return had_runtime;
        }

        let previous_error = self.error_message.clone();
        if self.occluded {
            self.set_mounted_webview_visible(false);
            return self.error_message != previous_error;
        }

        let Some(logical_bounds) = WebViewBounds::from_logical(
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
        ) else {
            self.set_mounted_webview_visible(false);
            return self.error_message != previous_error;
        };

        if self.active_url.is_none() {
            if self.mount_failed {
                return false;
            }
            if let Err(err) = self.ensure_server_started() {
                self.mount_failed = true;
                self.error_message = Some(err.to_string());
                return self.error_message != previous_error;
            }
        }

        let (Some(url), Some(allowed_origin)) =
            (self.active_url.clone(), self.active_origin.clone())
        else {
            return self.error_message != previous_error;
        };

        let wry_rect = to_wry_rect(logical_bounds);

        if self.webview.is_none() {
            if self.mount_failed {
                return false;
            }
            match WebViewBuilder::new()
                .with_url(&url)
                .with_bounds(wry_rect)
                .with_visible(true)
                .with_focused(false)
                .with_navigation_handler(move |destination| {
                    is_allowed_ambient_navigation(&allowed_origin, &destination)
                })
                .with_new_window_req_handler(|_destination, _features| NewWindowResponse::Deny)
                .build_as_child(window)
            {
                Ok(webview) => {
                    self.webview = Some(webview);
                    self.webview_hidden = false;
                    self.synced_bounds = Some(logical_bounds);
                    self.mount_failed = false;
                    self.error_message = None;
                    return true;
                }
                Err(err) => {
                    self.mount_failed = true;
                    self.error_message = Some(format!("failed to mount ambient WKWebView: {err}"));
                    return self.error_message != previous_error;
                }
            }
        }

        let mut bounds_ok = true;
        if let Some(webview) = &self.webview
            && self.synced_bounds != Some(logical_bounds)
        {
            match webview.set_bounds(wry_rect) {
                Ok(()) => {
                    self.synced_bounds = Some(logical_bounds);
                    self.error_message = None;
                }
                Err(err) => {
                    bounds_ok = false;
                    self.error_message =
                        Some(format!("failed to sync ambient WebView bounds: {err}"));
                }
            }
        }
        if bounds_ok {
            self.set_mounted_webview_visible(true);
        } else {
            self.set_mounted_webview_visible(false);
        }

        self.error_message != previous_error
    }

    /// Materializes the embedded ambient WASM bundle and starts the loopback `ArtifactServer` idempotently.
    ///
    /// Returns `CoreError::BackendFailure` if writing assets, binding loopback, or mounting fails,
    /// leaving `server` and `active_origin` unset.
    fn ensure_server_started(&mut self) -> Result<(), CoreError> {
        if self.server.is_some() && self.active_origin.is_some() {
            return Ok(());
        }
        let resolved = materialize_ambient_wasm_artifact(&self.bundle_directory)?;
        let server = ArtifactServer::start()?;
        let _entry_url = server.mount(resolved)?;
        let origin = server.base_url();
        self.active_origin = Some(origin);
        self.server = Some(server);
        self.refresh_active_url();
        self.mount_failed = false;
        self.error_message = None;
        Ok(())
    }

    /// Returns `true` when the ambient WASM animation loop should actively advance frames.
    const fn should_animate_now(&self) -> bool {
        self.state.should_animate(self.window_is_active) && !self.occluded
    }

    /// Synchronizes the mounted `WKWebView` pause state with `should_animate_now()` (`RULE-027`).
    fn sync_webview_pause_script(&mut self) {
        if let Some(webview) = &self.webview {
            let paused_js = if self.should_animate_now() {
                "false"
            } else {
                "true"
            };
            let script = format!(
                "window.__codeBuddyAmbientPending = Object.assign(window.__codeBuddyAmbientPending || {{}}, {{ paused: {paused_js} }}); if (window.__codeBuddyAmbient) window.__codeBuddyAmbient.setPaused({paused_js});"
            );
            if let Err(err) = webview.evaluate_script(&script) {
                self.error_message = Some(format!("failed to update ambient pause state: {err}"));
            } else {
                self.error_message = None;
            }
        }
    }

    /// Recomputes `active_url` with current `preset` and `paused` query flags from `active_origin`.
    fn refresh_active_url(&mut self) {
        let Some(origin) = self.active_origin.as_deref() else {
            self.active_url = None;
            return;
        };
        let paused_flag = if self.should_animate_now() { 0 } else { 1 };
        self.active_url = Some(format!(
            "{origin}/index.html?preset={}&paused={paused_flag}",
            self.state.preset().id()
        ));
    }

    /// Toggles the mounted `WKWebView` child view visibility only when it differs from `webview_hidden`.
    fn set_mounted_webview_visible(&mut self, visible: bool) {
        let should_be_hidden = !visible;
        if let Some(webview) = &self.webview
            && self.webview_hidden != should_be_hidden
        {
            match webview.set_visible(visible) {
                Ok(()) => self.webview_hidden = should_be_hidden,
                Err(err) => {
                    let action = if visible { "show" } else { "hide" };
                    self.error_message = Some(format!("failed to {action} ambient WebView: {err}"));
                }
            }
        }
    }
}

/// Validates that navigation inside the ambient sliver stays strictly on its own loopback origin or `about:blank`.
fn is_allowed_ambient_navigation(allowed_origin: &str, destination: &str) -> bool {
    let trimmed = destination.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return true;
    }
    let Some(rest) = trimmed.strip_prefix(allowed_origin) else {
        return false;
    };
    rest.is_empty() || rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#')
}

/// Resolves the macOS cache directory for materializing the built-in ambient WASM bundle.
fn default_ambient_bundle_directory() -> PathBuf {
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join(AMBIENT_CACHE_RELATIVE_DIR);
    }
    std::env::temp_dir().join(AMBIENT_TEMP_DIR_NAME)
}

/// Renders the optional top-middle `44 px` ambient Rust → WASM visualization sliver above the Terminal.
///
/// The `WKWebView` leaf canvas and the subtle right-hand preset switcher live in disjoint flex
/// siblings so GPUI controls never overlap native AppKit `WKWebView` bounds. The bounds-syncing
/// `canvas` stays mounted unconditionally so resizes and recovery always reach `sync_bounds`.
pub(crate) fn render_ambient_sliver(
    host: &AmbientSliverHost,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let preset_label = host.preset().label();
    let inline_error = (!host.is_webview_mounted())
        .then(|| host.error_message().map(ToOwned::to_owned))
        .flatten();
    let shell_entity = cx.entity().clone();

    let webview_slot = canvas(
        move |bounds, window, cx| {
            shell_entity.update(cx, |shell, cx| {
                shell.sync_ambient_webview_bounds(bounds, window, cx);
            });
        },
        |_bounds, (), _window, _cx| {},
    )
    .size_full();

    div()
        .id("ambient-wasm-sliver")
        .flex_shrink_0()
        .w_full()
        .h(px(theme::AMBIENT_SLIVER_HEIGHT_PX))
        .flex()
        .flex_row()
        .items_center()
        .bg(rgb(colors.bg_window))
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .overflow_hidden()
        .child(
            div()
                .id("ambient-wasm-canvas-slot")
                .relative()
                .flex_1()
                .min_w_0()
                .h_full()
                .bg(rgb(colors.bg_window))
                .child(webview_slot)
                .when_some(inline_error, |el, message| {
                    el.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .px_3()
                            .text_xs()
                            .text_color(rgb(colors.status_error))
                            .child(message),
                    )
                }),
        )
        .child(
            div()
                .id("ambient-preset-controls")
                .flex_shrink_0()
                .h_full()
                .px_2()
                .flex()
                .items_center()
                .gap_1()
                .bg(rgb(colors.bg_panel))
                .border_l_1()
                .border_color(rgb(colors.border_subtle))
                .child(sliver_icon_button(
                    "ambient-preset-prev",
                    "‹",
                    colors.text_secondary,
                    colors,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.prev_ambient_preset(window, cx);
                    }),
                ))
                .child(
                    div()
                        .id("ambient-preset-pill")
                        .min_w(px(PRESET_PILL_MIN_WIDTH_PX))
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, window, cx| {
                                cx.stop_propagation();
                                shell.next_ambient_preset(window, cx);
                            }),
                        )
                        .child(preset_label),
                )
                .child(sliver_icon_button(
                    "ambient-preset-next",
                    "›",
                    colors.text_secondary,
                    colors,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.next_ambient_preset(window, cx);
                    }),
                ))
                .child(sliver_icon_button(
                    "ambient-sliver-hide",
                    "×",
                    colors.text_muted,
                    colors,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.toggle_ambient_sliver(window, cx);
                    }),
                )),
        )
}

/// Renders a compact icon-style GPUI button inside the right-hand ambient sliver control strip.
fn sliver_icon_button(
    id: &'static str,
    label: &'static str,
    text_color: u32,
    colors: ThemeColors,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_1p5()
        .py_0p5()
        .rounded_sm()
        .cursor_pointer()
        .text_xs()
        .text_color(rgb(text_color))
        .hover(move |style| {
            style
                .bg(rgb(colors.bg_surface_hover))
                .text_color(rgb(colors.text_primary))
        })
        .on_mouse_down(MouseButton::Left, on_click)
        .child(label)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// Monotonic counter keeping concurrent test fixture directories unique within the process.
    static NEXT_AMBIENT_HOST_DIR_ID: AtomicU64 = AtomicU64::new(1);

    /// RAII temporary fixture directory removed automatically when dropped.
    struct TestFixtureDir {
        /// Absolute path to the temporary fixture directory on disk.
        path: PathBuf,
    }

    impl TestFixtureDir {
        /// Creates a fresh temporary directory prefixed with `prefix` under `std::env::temp_dir()`.
        fn new(prefix: &str) -> Result<Self, std::io::Error> {
            let id = NEXT_AMBIENT_HOST_DIR_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "code-buddy-ambient-host-test-{prefix}-{}-{id}",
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
    fn host_starts_lazy_and_tears_down_completely_when_toggled_off() -> TestResult {
        let dir = TestFixtureDir::new("lazy-lifecycle")?;
        let mut host = AmbientSliverHost::with_bundle_directory(
            AmbientSliverState::default(),
            true,
            dir.path.clone(),
        );

        assert!(!host.is_visible());
        assert_eq!(host.preset(), AmbientPreset::AuroraDrift);
        assert!(!host.is_server_running());
        assert!(!host.is_webview_mounted());
        assert_eq!(host.active_url(), None);

        assert!(host.toggle_visible()?);
        assert!(host.is_visible());
        assert!(host.is_server_running());
        assert!(!host.is_webview_mounted());
        assert!(host.active_url().is_some_and(|url| {
            url.starts_with("http://127.0.0.1:") && url.ends_with("/index.html?preset=0&paused=0")
        }));

        assert_eq!(host.next_preset(), AmbientPreset::LiquidPlasma);
        assert!(
            host.active_url()
                .is_some_and(|url| url.ends_with("/index.html?preset=1&paused=0"))
        );

        host.set_window_active(false);
        assert!(
            host.active_url()
                .is_some_and(|url| url.ends_with("/index.html?preset=1&paused=1"))
        );

        host.set_window_active(true);
        assert!(
            host.active_url()
                .is_some_and(|url| url.ends_with("/index.html?preset=1&paused=0"))
        );

        assert_eq!(host.prev_preset(), AmbientPreset::AuroraDrift);
        assert_eq!(host.prev_preset(), AmbientPreset::LavaFlow);
        assert!(
            host.active_url()
                .is_some_and(|url| url.ends_with("/index.html?preset=3&paused=0"))
        );

        assert!(!host.toggle_visible()?);
        assert!(!host.is_visible());
        assert!(!host.is_server_running());
        assert!(!host.is_webview_mounted());
        assert_eq!(host.active_url(), None);
        assert_eq!(host.preset(), AmbientPreset::LavaFlow);

        assert!(host.toggle_visible()?);
        assert!(
            host.active_url()
                .is_some_and(|url| url.ends_with("/index.html?preset=3&paused=0"))
        );
        Ok(())
    }

    #[test]
    fn failed_toggle_on_leaves_state_hidden_and_unmounted() -> TestResult {
        let dir = TestFixtureDir::new("failed-toggle")?;
        let blocking_file = dir.path.join("not-a-directory");
        fs::write(&blocking_file, b"file-blocks-mkdir")?;

        let mut host = AmbientSliverHost::with_bundle_directory(
            AmbientSliverState::default(),
            true,
            blocking_file,
        );

        let result = host.toggle_visible();
        assert!(matches!(result, Err(CoreError::BackendFailure { .. })));
        assert!(!host.is_visible());
        assert!(!host.is_server_running());
        assert!(!host.is_webview_mounted());
        assert_eq!(host.active_url(), None);
        Ok(())
    }

    #[test]
    fn ambient_navigation_handler_allows_only_own_loopback_origin_or_blank() {
        let origin = "http://127.0.0.1:43210";
        assert!(is_allowed_ambient_navigation(
            origin,
            "http://127.0.0.1:43210/index.html?preset=2&paused=0"
        ));
        assert!(is_allowed_ambient_navigation(origin, "about:blank"));
        assert!(!is_allowed_ambient_navigation(
            origin,
            "http://127.0.0.1:432109/evil"
        ));
        assert!(!is_allowed_ambient_navigation(
            origin,
            "https://example.com"
        ));
        assert!(!is_allowed_ambient_navigation(
            origin,
            "javascript:alert(1)"
        ));
        assert!(!is_allowed_ambient_navigation(origin, "file:///etc/passwd"));
    }

    #[test]
    fn set_occluded_pauses_non_destructively_without_dropping_server_or_mutating_visibility()
    -> TestResult {
        let dir = TestFixtureDir::new("modal-occlusion")?;
        let mut host = AmbientSliverHost::with_bundle_directory(
            AmbientSliverState::default(),
            true,
            dir.path.clone(),
        );

        assert!(!host.is_occluded());
        assert!(host.toggle_visible()?);
        let initial_url = host.active_url().map(ToOwned::to_owned);
        assert!(
            initial_url
                .as_deref()
                .is_some_and(|url| url.ends_with("paused=0"))
        );
        assert!(host.is_server_running());

        host.set_occluded(true);
        assert!(host.is_occluded());
        assert!(host.is_visible());
        assert!(host.is_server_running());
        assert!(
            host.active_url()
                .is_some_and(|url| url.ends_with("/index.html?preset=0&paused=1"))
        );

        host.set_window_active(false);
        host.set_window_active(true);
        assert!(
            host.active_url()
                .is_some_and(|url| url.ends_with("/index.html?preset=0&paused=1")),
            "window reactivation must stay paused while modal occlusion is active"
        );

        host.set_occluded(false);
        assert!(!host.is_occluded());
        assert!(host.is_visible());
        assert!(host.is_server_running());
        assert_eq!(host.active_url(), initial_url.as_deref());

        host.set_window_active(false);
        host.set_occluded(true);
        host.set_occluded(false);
        assert!(
            host.active_url()
                .is_some_and(|url| url.ends_with("/index.html?preset=0&paused=1")),
            "unoccluding while window is blurred must stay paused"
        );
        host.set_window_active(true);
        assert!(
            host.active_url()
                .is_some_and(|url| url.ends_with("/index.html?preset=0&paused=0"))
        );
        Ok(())
    }

    #[test]
    fn invalidate_bounds_clears_cached_bounds_without_tearing_down_runtime() -> TestResult {
        let dir = TestFixtureDir::new("invalidate-bounds")?;
        let mut host = AmbientSliverHost::with_bundle_directory(
            AmbientSliverState::default(),
            true,
            dir.path.clone(),
        );
        assert!(host.toggle_visible()?);
        let original_url = host.active_url().map(ToOwned::to_owned);
        host.synced_bounds = WebViewBounds::from_logical(264.0, 0.0, 600.0, 44.0);
        assert!(host.synced_bounds.is_some());

        host.invalidate_bounds();

        assert_eq!(host.synced_bounds, None);
        assert!(host.is_visible());
        assert!(host.is_server_running());
        assert_eq!(host.active_url().map(ToOwned::to_owned), original_url);
        Ok(())
    }
}
