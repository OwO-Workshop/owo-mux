#[cfg(test)]
use std::path::Path;

use gpui::{
    AnyElement, Bounds, Context, FontWeight, MouseButton, Pixels, Window, canvas, div, prelude::*,
    px, rgb,
};
#[cfg(test)]
use owo_mux_core::{ArtifactError, ArtifactResolver, DiscoveredArtifactKind};
use owo_mux_core::{
    CoreError, DiscoveredArtifact, DiscoveredArtifactTarget, HostId, ResolvedArtifact, SessionId,
    ThemeColors, WebViewBounds, is_allowed_navigation_url, is_degenerate_artifact_title,
};
use wry::dpi::{LogicalPosition, LogicalSize};
use wry::{NewWindowResponse, Rect, WebView, WebViewBuilder};

#[cfg(test)]
use crate::artifact_server::materialize_sample_wasm_artifact;
use crate::artifact_server::{ArtifactHotReloadHandle, ArtifactServer};
use crate::cockpit_shell::CockpitShell;
use crate::panels::simple_tooltip_builder;
#[cfg(test)]
use crate::remote_artifact::{
    FetchedRemoteArtifact, RemoteArtifactRequest, lookup_cached_remote_artifact,
};
use crate::remote_artifact::{RemoteArtifactError, remote_artifact_pull_display_path};

/// Empty-state heading rendered in the Artifacts tab when the active Session has zero valid artifacts (`PROG-051`).
pub(crate) const EMPTY_ARTIFACTS_HEADING: &str = "No artifacts";
/// Standard 16:10 browser viewport horizontal ratio numerator for hovered Artifact previews (`PROG-051`).
pub(crate) const PREVIEW_ASPECT_WIDTH: f32 = 16.0;
/// Standard 16:10 browser viewport vertical ratio numerator for hovered Artifact previews (`PROG-051`).
pub(crate) const PREVIEW_ASPECT_HEIGHT: f32 = 10.0;
/// Virtual desktop browser width in logical pixels scaled into the compact hover preview (`1280x800` matches standard 16:10 viewports).
pub(crate) const PREVIEW_DESKTOP_VIRTUAL_WIDTH_PX: f32 = 1_280.0;
/// Total horizontal inset in logical pixels reserved for left and right padding around the hover preview (`8 px` per side).
pub(crate) const PREVIEW_HORIZONTAL_INSET_PX: f32 = 16.0;
/// Maximum fraction divisor of the drawer height a hover preview viewport may occupy (`3.0` enforces `<= 1/3` drawer height).
pub(crate) const PREVIEW_MAX_HEIGHT_DIVISOR: f32 = 3.0;
/// Lower zoom clamp applied to `WKWebView::zoom` so narrow drawers stay legible (`PROG-051`).
pub(crate) const PREVIEW_MIN_ZOOM_FACTOR: f64 = 0.18;
/// Upper zoom clamp applied to `WKWebView::zoom` so wide drawers never upscale past 100% (`PROG-051`).
pub(crate) const PREVIEW_MAX_ZOOM_FACTOR: f64 = 1.0;
/// Fixed logical height in pixels of the slim hover preview header bar displaying the hovered artifact title and `"Preview"` label.
pub(crate) const PREVIEW_HEADER_HEIGHT_PX: f32 = 22.0;
/// Debounce delay in milliseconds before hovering an artifact row activates WebKit/SSH preview loading (`160 ms` prevents sweep spam).
pub(crate) const PREVIEW_HOVER_DEBOUNCE_MS: u64 = 160;
/// Grace delay in milliseconds after leaving an artifact row before dismissing an active preview (`120 ms` prevents gap flicker between rows).
pub(crate) const PREVIEW_HOVER_LEAVE_GRACE_MS: u64 = 120;
/// Minimum zoom delta required before issuing another `WKWebView::zoom` call on resize.
const PREVIEW_ZOOM_EPSILON: f64 = 0.001;

/// Computed browser-aspect-ratio dimensions and `WKWebView` page zoom for the bottom Artifact hover preview.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ArtifactPreviewLayout {
    /// Available horizontal width of the preview viewport in logical pixels (`(drawer_width - 16).max(0)`).
    pub(crate) preview_width_px: f32,
    /// Height of the preview viewport in logical pixels preserving 16:10 while capped at `<= 1/3` drawer height.
    pub(crate) preview_height_px: f32,
    /// Page zoom scale factor passed to `WKWebView::zoom` so a `1280 px` desktop page fits crisply inside `preview_width_px`.
    pub(crate) zoom_factor: f64,
}

/// Computes the clamped `WKWebView` page zoom factor scaling a `1280 px` virtual browser width into `preview_width_px` (`RULE-027`).
pub(crate) fn compute_preview_zoom_factor(preview_width_px: f32) -> f64 {
    if !preview_width_px.is_finite() || preview_width_px <= 0.0 {
        return PREVIEW_MIN_ZOOM_FACTOR;
    }
    (f64::from(preview_width_px) / f64::from(PREVIEW_DESKTOP_VIRTUAL_WIDTH_PX))
        .clamp(PREVIEW_MIN_ZOOM_FACTOR, PREVIEW_MAX_ZOOM_FACTOR)
}

/// Computes the bottom-pinned 16:10 hover preview viewport geometry capped at `<= 1/3` of the Artifacts drawer height (`RULE-024`, `RULE-027`).
pub(crate) fn compute_artifact_preview_layout(
    drawer_width_px: f32,
    drawer_height_px: f32,
) -> ArtifactPreviewLayout {
    if !drawer_width_px.is_finite()
        || !drawer_height_px.is_finite()
        || drawer_width_px <= 0.0
        || drawer_height_px <= 0.0
    {
        return ArtifactPreviewLayout {
            preview_width_px: 0.0,
            preview_height_px: 0.0,
            zoom_factor: PREVIEW_MIN_ZOOM_FACTOR,
        };
    }
    let preview_width_px = (drawer_width_px - PREVIEW_HORIZONTAL_INSET_PX).max(0.0);
    if preview_width_px <= 0.0 {
        return ArtifactPreviewLayout {
            preview_width_px: 0.0,
            preview_height_px: 0.0,
            zoom_factor: PREVIEW_MIN_ZOOM_FACTOR,
        };
    }
    let aspect_height_px = preview_width_px * PREVIEW_ASPECT_HEIGHT / PREVIEW_ASPECT_WIDTH;
    let max_height_px = (drawer_height_px / PREVIEW_MAX_HEIGHT_DIVISOR).max(0.0);
    let preview_height_px = aspect_height_px.min(max_height_px);
    let zoom_factor = compute_preview_zoom_factor(preview_width_px);
    ArtifactPreviewLayout {
        preview_width_px,
        preview_height_px,
        zoom_factor,
    }
}

/// Stable identifier tying hover preview state to a specific Session's discovered Artifact across list reorders.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ArtifactPreviewKey {
    /// Owning Session identifier.
    pub(crate) session_id: SessionId,
    /// Normalized deduplication key within the Session's artifact buffer.
    pub(crate) dedup_key: String,
}

impl ArtifactPreviewKey {
    /// Extracts the stable hover preview key for `item`.
    pub(crate) fn from_artifact(item: &DiscoveredArtifact) -> Self {
        Self {
            session_id: item.session_id,
            dedup_key: item.dedup_key.clone(),
        }
    }
}

/// Render status of the bottom-pinned hover preview slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ArtifactPreviewStatus {
    /// Remote SSH preview fetch is in flight; render `"Loading preview…"` without mounting `WKWebView`.
    Loading,
    /// Local, URL, or cached remote HTML is loaded in `ArtifactPanelHost`; mount/sync `WKWebView` over the canvas.
    Ready,
    /// Preview resolution, SSH pull, or WebKit mount failed; display the concise error fallback inside the slot.
    Error(String),
}

/// Currently visible bottom-pinned hover preview metadata and status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ActiveArtifactPreview {
    /// Stable key of the artifact currently displayed in the preview box.
    pub(crate) key: ArtifactPreviewKey,
    /// Display title rendered in the 22 px preview header bar.
    pub(crate) title: String,
    /// Current loading, ready, or error status for the 16:10 viewport.
    pub(crate) status: ArtifactPreviewStatus,
}

/// Result returned when the pointer leaves an artifact row (`ArtifactHoverPreviewState::clear_hover_if_matches`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HoverLeaveOutcome {
    /// Leave belonged to a previously hovered row after the pointer already entered another row.
    Ignored,
    /// Pointer left before debounce fired so pending hover state was cleared immediately with zero timer cost.
    DismissedImmediately,
    /// An active preview is visible; schedule a short leave-grace timer with `generation` to avoid row-gap flicker.
    ScheduleGrace { generation: u64 },
}

/// Pure debounced hover-preview state machine guarding row-switch races, leave grace, occlusion, and stale async fetches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ArtifactHoverPreviewState {
    /// Currently hovered artifact row key, or `None` when idle.
    hovered_key: Option<ArtifactPreviewKey>,
    /// Snapshot of the currently hovered `DiscoveredArtifact` awaiting debounce activation.
    hovered_item: Option<DiscoveredArtifact>,
    /// Currently visible bottom preview state, if any.
    active_preview: Option<ActiveArtifactPreview>,
    /// `true` while a short leave-grace timer is pending after leaving an active row.
    leave_grace_pending: bool,
    /// Monotonic generation token invalidating stale hover debounce and leave-grace timers.
    hover_generation: u64,
    /// Monotonic generation token invalidating stale background remote SSH preview fetches.
    fetch_generation: u64,
}

impl ArtifactHoverPreviewState {
    /// Creates an idle hover-preview state machine with zero active preview.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Returns the currently active bottom preview metadata and status, if any.
    pub(crate) fn active_preview(&self) -> Option<&ActiveArtifactPreview> {
        self.active_preview.as_ref()
    }

    /// Returns the currently hovered artifact key, if any.
    #[cfg(test)]
    pub(crate) fn hovered_key(&self) -> Option<&ArtifactPreviewKey> {
        self.hovered_key.as_ref()
    }

    /// Returns `true` while any bottom preview container (loading, ready, or error) is active.
    #[cfg(test)]
    pub(crate) fn is_active(&self) -> bool {
        self.active_preview.is_some()
    }

    /// Returns `true` when the active preview is ready to display its native `WKWebView`.
    pub(crate) fn is_ready(&self) -> bool {
        matches!(
            self.active_preview.as_ref().map(|preview| &preview.status),
            Some(ArtifactPreviewStatus::Ready)
        )
    }

    /// Records pointer entry onto `item`, returning `Some(generation)` when the caller should schedule the hover debounce timer.
    ///
    /// Saturates `hover_generation` on purpose because `u64` headroom exceeds any app lifetime (`PROG-072`).
    pub(crate) fn begin_hover(&mut self, item: DiscoveredArtifact) -> Option<u64> {
        let key = ArtifactPreviewKey::from_artifact(&item);
        if self.hovered_key.as_ref() == Some(&key) {
            if self.leave_grace_pending {
                self.leave_grace_pending = false;
                self.hovered_item = Some(item);
                self.hover_generation = self.hover_generation.saturating_add(1);
                if self
                    .active_preview
                    .as_ref()
                    .is_some_and(|preview| preview.key == key)
                {
                    return None;
                }
                return Some(self.hover_generation);
            }
            return None;
        }
        self.leave_grace_pending = false;
        self.hovered_key = Some(key);
        self.hovered_item = Some(item);
        self.hover_generation = self.hover_generation.saturating_add(1);
        Some(self.hover_generation)
    }

    /// Consumes a fired hover debounce timer for `generation`, returning the hovered artifact only when still current.
    ///
    /// Saturates `fetch_generation` on purpose because `u64` headroom exceeds any app lifetime (`PROG-072`).
    pub(crate) fn activate_debounced_hover(&mut self, generation: u64) -> Option<DiscoveredArtifact> {
        if self.hover_generation != generation || self.leave_grace_pending {
            return None;
        }
        let item = self.hovered_item.clone()?;
        self.fetch_generation = self.fetch_generation.saturating_add(1);
        Some(item)
    }

    /// Transitions the active preview into `Loading` for a background remote SSH fetch and returns its fetch generation token.
    ///
    /// Saturates `fetch_generation` on purpose because `u64` headroom exceeds any app lifetime (`PROG-072`).
    pub(crate) fn set_preview_loading(&mut self, key: ArtifactPreviewKey, title: String) -> u64 {
        self.fetch_generation = self.fetch_generation.saturating_add(1);
        self.active_preview = Some(ActiveArtifactPreview {
            key,
            title,
            status: ArtifactPreviewStatus::Loading,
        });
        self.fetch_generation
    }

    /// Marks `key` ready to mount and display inside the bottom `WKWebView` preview slot.
    pub(crate) fn set_preview_ready(&mut self, key: ArtifactPreviewKey, title: String) {
        self.active_preview = Some(ActiveArtifactPreview {
            key,
            title,
            status: ArtifactPreviewStatus::Ready,
        });
    }

    /// Marks `key` failed with a concise user-facing fallback error rendered inside the preview box.
    pub(crate) fn set_preview_error(
        &mut self,
        key: ArtifactPreviewKey,
        title: String,
        message: String,
    ) {
        self.active_preview = Some(ActiveArtifactPreview {
            key,
            title,
            status: ArtifactPreviewStatus::Error(message),
        });
    }

    /// Marks an in-flight remote preview fetch ready when `fetch_generation` and `key` still match the active preview.
    pub(crate) fn complete_remote_fetch_ready(
        &mut self,
        fetch_generation: u64,
        key: &ArtifactPreviewKey,
    ) -> bool {
        if self.fetch_generation != fetch_generation {
            return false;
        }
        let Some(active) = self.active_preview.as_mut() else {
            return false;
        };
        if &active.key != key {
            return false;
        }
        active.status = ArtifactPreviewStatus::Ready;
        true
    }

    /// Marks an in-flight remote preview fetch failed when `fetch_generation` and `key` still match the active preview.
    pub(crate) fn complete_remote_fetch_error(
        &mut self,
        fetch_generation: u64,
        key: &ArtifactPreviewKey,
        message: String,
    ) -> bool {
        if self.fetch_generation != fetch_generation {
            return false;
        }
        let Some(active) = self.active_preview.as_mut() else {
            return false;
        };
        if &active.key != key {
            return false;
        }
        active.status = ArtifactPreviewStatus::Error(message);
        true
    }

    /// Handles pointer exit from `key`, ignoring stale leaves when another row is already hovered.
    ///
    /// Saturates `hover_generation` on purpose because `u64` headroom exceeds any app lifetime (`PROG-072`).
    pub(crate) fn clear_hover_if_matches(&mut self, key: &ArtifactPreviewKey) -> HoverLeaveOutcome {
        if self.hovered_key.as_ref() != Some(key) {
            return HoverLeaveOutcome::Ignored;
        }
        self.hover_generation = self.hover_generation.saturating_add(1);
        if self.active_preview.is_none() {
            self.hovered_key = None;
            self.hovered_item = None;
            self.leave_grace_pending = false;
            return HoverLeaveOutcome::DismissedImmediately;
        }
        self.leave_grace_pending = true;
        HoverLeaveOutcome::ScheduleGrace {
            generation: self.hover_generation,
        }
    }

    /// Completes a pending leave-grace timer for `generation`, dismissing the preview only if no row was re-entered.
    pub(crate) fn finish_leave_grace(&mut self, generation: u64) -> bool {
        if !self.leave_grace_pending || self.hover_generation != generation {
            return false;
        }
        self.dismiss()
    }

    /// Immediately clears all hover and preview state and invalidates pending debounce, grace, and fetch tokens.
    ///
    /// Saturates generations on purpose because `u64` headroom exceeds any app lifetime (`PROG-072`).
    pub(crate) fn dismiss(&mut self) -> bool {
        let had_state = self.hovered_key.is_some()
            || self.hovered_item.is_some()
            || self.active_preview.is_some()
            || self.leave_grace_pending;
        self.hovered_key = None;
        self.hovered_item = None;
        self.active_preview = None;
        self.leave_grace_pending = false;
        self.hover_generation = self.hover_generation.saturating_add(1);
        self.fetch_generation = self.fetch_generation.saturating_add(1);
        had_state
    }
}

/// Converts logical `WebViewBounds` into a `wry::Rect` for child `WKWebView` positioning (`RULE-027`).
fn to_wry_rect(bounds: WebViewBounds) -> Rect {
    Rect {
        position: LogicalPosition::new(f64::from(bounds.x), f64::from(bounds.y)).into(),
        size: LogicalSize::new(f64::from(bounds.width), f64::from(bounds.height)).into(),
    }
}

/// Filters out degenerate discovered artifacts whose title is empty, whitespace-only, or dot/ellipsis-only (`RULE-027`).
pub(crate) fn filter_valid_artifacts(items: &[DiscoveredArtifact]) -> Vec<&DiscoveredArtifact> {
    items
        .iter()
        .filter(|item| !is_degenerate_artifact_title(&item.title))
        .collect()
}

/// Borrowed active hover-preview view model passed into `render_artifact_tab_content`.
#[derive(Clone, Copy)]
pub(crate) struct ArtifactPreviewProps<'a> {
    /// Display title of the currently hovered artifact rendered in the slim 22 px preview header.
    pub(crate) title: &'a str,
    /// Current loading, ready, or error state for the 16:10 preview slot.
    pub(crate) status: &'a ArtifactPreviewStatus,
    /// Computed 16:10 viewport size and `WKWebView` zoom scale capped at `<= 1/3` drawer height.
    pub(crate) layout: ArtifactPreviewLayout,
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
    /// Active debounced hover preview pinned to the bottom of the drawer, or `None` when idle.
    pub(crate) preview: Option<ArtifactPreviewProps<'a>>,
}

/// Lazily-mounted `wry` (`WKWebView`) host and loopback asset server manager shared by MCP commands and hover previews.
///
/// Field declaration order is load-bearing: `webview` drops before `server` so `WKWebView`
/// detaches its child `NSView` before the local loopback listener shuts down.
pub struct ArtifactPanelHost {
    /// Lazily mounted native `WKWebView` child attached to the GPUI window while a preview is active.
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
    /// Last page zoom factor applied to `WKWebView`, cleared on navigation or teardown so zoom stays locked.
    synced_zoom: Option<f64>,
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
            synced_zoom: None,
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
        self.synced_zoom = None;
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
        self.synced_zoom = None;
        self.failed_mount_url = None;
        self.webview_hidden = false;
        self.revision = None;
        self.clear_error();
    }

    /// Lazily mounts, positions, and zooms the child `wry::WebView` over the bottom preview canvas rect.
    ///
    /// Returns `true` when mount status or error state changed so the caller can trigger a GPUI repaint.
    pub fn sync_preview_bounds(
        &mut self,
        bounds: Bounds<Pixels>,
        zoom_factor: f64,
        window: &mut Window,
    ) -> bool {
        if !self.desired_visible {
            let previous_error = self.error_message.clone();
            self.set_mounted_webview_visible(false);
            return self.error_message != previous_error;
        }

        let Some(url) = self.active_url.clone() else {
            let was_mounted = self.webview.take().is_some();
            self.synced_bounds = None;
            self.synced_zoom = None;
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

        let effective_zoom = if zoom_factor.is_finite() {
            zoom_factor.clamp(PREVIEW_MIN_ZOOM_FACTOR, PREVIEW_MAX_ZOOM_FACTOR)
        } else {
            compute_preview_zoom_factor(logical_bounds.width as f32)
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
                .with_focused(false)
                .with_autoplay(false)
                .with_hotkeys_zoom(false)
                .with_navigation_handler(|destination| is_allowed_navigation_url(&destination))
                .with_new_window_req_handler(|_destination, _features| NewWindowResponse::Deny)
                .build_as_child(window)
            {
                Ok(webview) => {
                    match webview.zoom(effective_zoom) {
                        Ok(()) => {
                            self.synced_zoom = Some(effective_zoom);
                            self.clear_error();
                        }
                        Err(err) => {
                            self.synced_zoom = None;
                            self.set_error(format!("failed to zoom preview WebView: {err}"));
                        }
                    }
                    self.webview = Some(webview);
                    self.webview_hidden = false;
                    self.synced_bounds = Some(logical_bounds);
                    self.failed_mount_url = None;
                    return true;
                }
                Err(err) => {
                    self.failed_mount_url = Some(url);
                    self.set_error(format!("failed to mount preview WKWebView: {err}"));
                    return self.error_message != previous_error;
                }
            }
        }

        let mut sync_error: Option<String> = None;
        if let Some(webview) = &self.webview {
            if self.synced_bounds != Some(logical_bounds) {
                match webview.set_bounds(wry_rect) {
                    Ok(()) => {
                        self.synced_bounds = Some(logical_bounds);
                    }
                    Err(err) => {
                        sync_error = Some(format!("failed to sync preview WebView bounds: {err}"));
                    }
                }
            }
            if self
                .synced_zoom
                .is_none_or(|prev| (prev - effective_zoom).abs() > PREVIEW_ZOOM_EPSILON)
            {
                match webview.zoom(effective_zoom) {
                    Ok(()) => {
                        self.synced_zoom = Some(effective_zoom);
                    }
                    Err(err) => {
                        sync_error = Some(format!("failed to zoom preview WebView: {err}"));
                    }
                }
            }
        }
        if let Some(err) = sync_error {
            self.set_error(err);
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

/// Renders the active-Session HTML Artifacts list and optional bottom-pinned 16:10 hover preview inside the unified right-hand drawer.
///
/// Hovering a row renders a debounced miniature `WKWebView` preview pinned to the bottom (`<= 1/3` drawer height).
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
        .when_some(list.preview, |el, preview| {
            el.child(render_artifact_hover_preview_container(preview, colors, cx))
        })
}

/// Renders the bottom-pinned compact 16:10 hover preview card with slim 22 px header and `WKWebView` bounds slot.
fn render_artifact_hover_preview_container(
    preview: ArtifactPreviewProps<'_>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let title = preview.title.to_string();
    let height_px = preview.layout.preview_height_px;
    let width_px = preview.layout.preview_width_px;
    let zoom_factor = preview.layout.zoom_factor;

    let viewport_body = match preview.status {
        ArtifactPreviewStatus::Ready if width_px >= 1.0 && height_px >= 1.0 => {
            let shell_entity = cx.entity().clone();
            canvas(
                move |bounds, window, cx| {
                    shell_entity.update(cx, |shell, cx| {
                        shell.sync_artifact_preview_webview_bounds(
                            bounds,
                            zoom_factor,
                            window,
                            cx,
                        );
                    });
                },
                |_bounds, (), _window, _cx| {},
            )
            .size_full()
            .into_any_element()
        }
        ArtifactPreviewStatus::Ready | ArtifactPreviewStatus::Loading => div()
            .id("artifact-hover-preview-loading")
            .size_full()
            .px_2()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child("Loading preview\u{2026}"),
            )
            .into_any_element(),
        ArtifactPreviewStatus::Error(message) => div()
            .id("artifact-hover-preview-error")
            .size_full()
            .px_2()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(rgb(colors.status_error))
                    .child(message.clone()),
            )
            .into_any_element(),
    };

    div()
        .id("artifact-hover-preview-container")
        .flex_shrink_0()
        .w_full()
        .border_t_1()
        .border_color(rgb(colors.border_subtle))
        .bg(rgb(colors.bg_panel))
        .px_2()
        .pt_1()
        .pb_2()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex_shrink_0()
                .w_full()
                .h(px(PREVIEW_HEADER_HEIGHT_PX))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .child(title),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child("Preview"),
                ),
        )
        .child(
            div()
                .id("artifact-hover-preview-viewport")
                .w_full()
                .h(px(height_px))
                .rounded_md()
                .overflow_hidden()
                .bg(rgb(colors.bg_window))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .child(viewport_body),
        )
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
    let item_for_hover = item.clone();
    let key_for_hover = ArtifactPreviewKey::from_artifact(item);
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
        .on_hover(cx.listener(move |shell, hovered: &bool, _window, cx| {
            if *hovered {
                shell.handle_artifact_row_hover_enter(item_for_hover.clone(), cx);
            } else {
                shell.handle_artifact_row_hover_leave(key_for_hover.clone(), cx);
            }
        }))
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

    #[test]
    fn compute_artifact_preview_layout_preserves_16_10_ratio_caps_one_third_height_and_clamps_zoom()
    {
        let tall = compute_artifact_preview_layout(296.0, 804.0);
        assert_eq!(tall.preview_width_px, 280.0);
        assert_eq!(tall.preview_height_px, 175.0);
        assert!((tall.preview_width_px / tall.preview_height_px - 1.6).abs() < 0.001);
        assert!(tall.preview_height_px <= 804.0 / 3.0);
        assert!((tall.zoom_factor - (280.0 / 1280.0)).abs() < 1e-6);

        let short = compute_artifact_preview_layout(296.0, 360.0);
        assert_eq!(short.preview_width_px, 280.0);
        assert_eq!(short.preview_height_px, 120.0);
        assert!(short.preview_height_px <= 360.0 / 3.0);

        let exact_boundary_height = 175.0 * 3.0;
        let at_cap = compute_artifact_preview_layout(296.0, exact_boundary_height);
        assert_eq!(at_cap.preview_height_px, 175.0);
        let just_below_cap = compute_artifact_preview_layout(296.0, exact_boundary_height - 3.0);
        assert_eq!(just_below_cap.preview_height_px, 174.0);

        let narrow = compute_artifact_preview_layout(120.0, 900.0);
        assert_eq!(narrow.preview_width_px, 104.0);
        assert_eq!(narrow.zoom_factor, PREVIEW_MIN_ZOOM_FACTOR);

        let ultrawide = compute_artifact_preview_layout(1800.0, 3000.0);
        assert_eq!(ultrawide.preview_width_px, 1784.0);
        assert_eq!(ultrawide.zoom_factor, PREVIEW_MAX_ZOOM_FACTOR);

        for (w, h) in [
            (0.0, 800.0),
            (296.0, 0.0),
            (-10.0, 800.0),
            (296.0, -50.0),
            (16.0, 800.0),
            (10.0, 800.0),
            (f32::NAN, 800.0),
            (296.0, f32::NAN),
            (f32::INFINITY, 800.0),
            (296.0, f32::NEG_INFINITY),
        ] {
            let layout = compute_artifact_preview_layout(w, h);
            assert_eq!(layout.preview_width_px, 0.0);
            assert_eq!(layout.preview_height_px, 0.0);
            assert_eq!(layout.zoom_factor, PREVIEW_MIN_ZOOM_FACTOR);
        }
    }

    #[test]
    fn hover_preview_state_handles_debounce_row_switch_races_occlusion_and_stale_fetch_tokens()
    -> Result<(), Box<dyn std::error::Error>> {
        let make_artifact = |seq: u64, key: &str, title: &str| DiscoveredArtifact {
            dedup_key: key.into(),
            session_id: SessionId::new(1),
            host_id: HostId::new("devbox"),
            is_remote_file: true,
            kind: DiscoveredArtifactKind::Html,
            source: DiscoveredArtifactSource::Text,
            title: title.into(),
            target: DiscoveredArtifactTarget::FilePath(format!("/workspace/{key}.html")),
            last_seen_seq: seq,
        };
        let item_a = make_artifact(1, "report-a", "Report A");
        let item_b = make_artifact(2, "report-b", "Report B");
        let key_a = ArtifactPreviewKey::from_artifact(&item_a);
        let key_b = ArtifactPreviewKey::from_artifact(&item_b);

        let mut state = ArtifactHoverPreviewState::new();
        assert!(!state.is_active());

        let gen_a = state.begin_hover(item_a.clone()).ok_or("expected gen_a")?;
        assert_eq!(state.begin_hover(item_a.clone()), None);
        assert_eq!(
            state.clear_hover_if_matches(&key_a),
            HoverLeaveOutcome::DismissedImmediately
        );
        assert_eq!(state.activate_debounced_hover(gen_a), None);

        let gen_a2 = state.begin_hover(item_a.clone()).ok_or("expected gen_a2")?;
        assert_eq!(state.activate_debounced_hover(gen_a2), Some(item_a.clone()));
        let fetch_a = state.set_preview_loading(key_a.clone(), item_a.title.clone());
        assert_eq!(
            state.active_preview().map(|p| &p.status),
            Some(&ArtifactPreviewStatus::Loading)
        );
        assert!(state.complete_remote_fetch_ready(fetch_a, &key_a));
        assert_eq!(
            state.active_preview().map(|p| &p.status),
            Some(&ArtifactPreviewStatus::Ready)
        );

        let gen_b = state.begin_hover(item_b.clone()).ok_or("expected gen_b")?;
        assert_eq!(
            state.clear_hover_if_matches(&key_a),
            HoverLeaveOutcome::Ignored
        );
        assert_eq!(state.activate_debounced_hover(gen_b), Some(item_b.clone()));
        let fetch_b = state.set_preview_loading(key_b.clone(), item_b.title.clone());

        assert!(!state.complete_remote_fetch_ready(fetch_a, &key_a));
        assert!(!state.complete_remote_fetch_error(fetch_a, &key_a, "stale".into()));
        assert_eq!(
            state.active_preview().map(|p| (&p.key, &p.status)),
            Some((&key_b, &ArtifactPreviewStatus::Loading))
        );

        let HoverLeaveOutcome::ScheduleGrace {
            generation: leave_gen,
        } = state.clear_hover_if_matches(&key_b)
        else {
            return Err("expected ScheduleGrace when leaving active preview".into());
        };
        assert_eq!(state.begin_hover(item_b.clone()), None);
        assert!(!state.finish_leave_grace(leave_gen));
        assert!(state.complete_remote_fetch_ready(fetch_b, &key_b));
        assert_eq!(
            state.active_preview().map(|p| &p.status),
            Some(&ArtifactPreviewStatus::Ready)
        );

        let HoverLeaveOutcome::ScheduleGrace {
            generation: final_leave,
        } = state.clear_hover_if_matches(&key_b)
        else {
            return Err("expected ScheduleGrace on final leave".into());
        };
        assert!(state.finish_leave_grace(final_leave));
        assert!(!state.is_active());
        assert_eq!(state.hovered_key(), None);

        let gen_occ = state
            .begin_hover(item_a.clone())
            .ok_or("expected gen_occ")?;
        let _ = state.activate_debounced_hover(gen_occ);
        let fetch_occ = state.set_preview_loading(key_a.clone(), item_a.title.clone());
        assert!(state.dismiss());
        assert!(!state.is_active());
        assert!(!state.dismiss());
        assert!(!state.complete_remote_fetch_ready(fetch_occ, &key_a));
        Ok(())
    }

    #[test]
    fn lookup_cached_remote_artifact_returns_hit_only_when_cached_file_exists_on_disk()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = TestFixtureDir::new("remote-preview-cache-hit")?;
        let cached_html = fixture.path.join("report.html");
        fs::write(&cached_html, b"<html><body>cached</body></html>")?;
        let resolved = ArtifactResolver::resolve_user_input(&cached_html.to_string_lossy())?;

        let request = RemoteArtifactRequest::RemoteFile {
            host: "devbox".into(),
            remote_path: "~/context/artifacts/report.html".into(),
        };
        let other_request = RemoteArtifactRequest::RemoteFile {
            host: "devbox".into(),
            remote_path: "~/context/artifacts/other.html".into(),
        };

        let mut cache = std::collections::HashMap::new();
        cache.insert(
            request.clone(),
            FetchedRemoteArtifact {
                fetch_dir: fixture.path.clone(),
                local_path: cached_html.clone(),
                resolved_artifact: resolved.clone(),
                display_target: "devbox:~/context/artifacts/report.html".into(),
                bytes_fetched: 32,
            },
        );

        let hit = lookup_cached_remote_artifact(&cache, &request);
        assert_eq!(hit.map(|entry| &entry.resolved_artifact), Some(&resolved));
        assert_eq!(lookup_cached_remote_artifact(&cache, &other_request), None);

        fs::remove_file(&cached_html)?;
        assert_eq!(lookup_cached_remote_artifact(&cache, &request), None);
        Ok(())
    }
}
