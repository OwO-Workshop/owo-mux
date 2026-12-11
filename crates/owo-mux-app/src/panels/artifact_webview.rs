use std::collections::{HashMap, HashSet};
#[cfg(test)]
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, Context, Div, FontWeight, ImageSource, MouseButton, ObjectFit, RenderImage,
    SharedString, Stateful, div, img, prelude::*, px, rgb,
};
#[cfg(test)]
use owo_mux_core::{ArtifactError, ArtifactResolver, DiscoveredArtifactKind};
use owo_mux_core::{
    CockpitController, CoreError, DiscoveredArtifact, DiscoveredArtifactTarget, HostId,
    ResolvedArtifact, SessionId, ThemeColors, WebViewBounds, artifact_file_modified_epoch_secs,
    format_artifacts_last_updated_label, format_compact_relative_age, is_degenerate_artifact_title,
};
use wry::WebView;

#[cfg(test)]
use crate::artifact_server::materialize_sample_wasm_artifact;
use crate::artifact_server::{ArtifactHotReloadHandle, ArtifactServer};
use crate::artifact_share::{discovered_artifact_share_key, is_shareable_discovered_artifact};
use crate::cockpit_shell::CockpitShell;
use crate::panels::{
    STATUS_BAR_HEIGHT_PX, SessionSectionCollapseState, render_link_icon, render_pop_out_icon,
    render_refresh_icon, simple_tooltip_builder,
};
#[cfg(test)]
use crate::remote_artifact::{
    FetchedRemoteArtifact, RemoteArtifactRequest, lookup_cached_remote_artifact,
};
use crate::remote_artifact::{RemoteArtifactError, remote_artifact_pull_display_path};
use crate::theme;

/// Horizontal left margin aligning the 1 px vertical tree rail directly beneath the workspace chevron (Treatment A).
const TREE_RAIL_MARGIN_LEFT_PX: f32 = 11.0;
/// Horizontal left padding separating tree children from the 1 px vertical tree rail (Treatment A).
const TREE_RAIL_PADDING_LEFT_PX: f32 = 9.0;
/// Vertical gap in logical pixels between consecutive rows inside a collapsible workspace tree (Treatment A).
const TREE_RAIL_ROW_GAP_PX: f32 = 3.0;
/// Diameter in logical pixels of status indicator dots in the Artifacts drawer footer.
const ARTIFACT_STATUS_DOT_PX: f32 = 6.0;

/// Empty-state heading rendered in the Artifacts tab when the active Session has zero valid artifacts (`PROG-051`).
pub(crate) const EMPTY_ARTIFACTS_HEADING: &str = "No artifacts";
/// Standard 16:10 browser viewport horizontal ratio numerator for hovered Artifact previews (`PROG-051`).
pub(crate) const PREVIEW_ASPECT_WIDTH: f32 = 16.0;
/// Standard 16:10 browser viewport vertical ratio numerator for hovered Artifact previews (`PROG-051`).
pub(crate) const PREVIEW_ASPECT_HEIGHT: f32 = 10.0;
/// Virtual full-desktop browser width in logical pixels rendered into the compact 16:10 hover preview (`1440×900`).
pub(crate) const PREVIEW_DESKTOP_VIRTUAL_WIDTH_PX: f32 = 1_440.0;
/// Total horizontal inset in logical pixels reserved for left and right padding around the hover preview (`8 px` per side).
pub(crate) const PREVIEW_HORIZONTAL_INSET_PX: f32 = 16.0;
/// Maximum fraction divisor of the drawer height a hover preview viewport may occupy (`3.0` enforces `<= 1/3` drawer height).
pub(crate) const PREVIEW_MAX_HEIGHT_DIVISOR: f32 = 3.0;
/// Lower scale clamp computed for the `1440×900` miniature desktop preview geometry (`PROG-051`).
pub(crate) const PREVIEW_MIN_ZOOM_FACTOR: f64 = 0.18;
/// Upper scale clamp preventing miniature desktop preview geometry from upscaling past 100% (`PROG-051`).
pub(crate) const PREVIEW_MAX_ZOOM_FACTOR: f64 = 1.0;
/// Fixed logical height in pixels of the slim hover preview header bar displaying the hovered artifact title and `"Preview"` label.
pub(crate) const PREVIEW_HEADER_HEIGHT_PX: f32 = 22.0;
/// Debounce delay in milliseconds before hovering an artifact row activates preview snapshot loading (`160 ms` prevents sweep spam).
pub(crate) const PREVIEW_HOVER_DEBOUNCE_MS: u64 = 160;
/// Grace delay in milliseconds after leaving an artifact row before dismissing an active preview (`120 ms` prevents gap flicker between rows).
pub(crate) const PREVIEW_HOVER_LEAVE_GRACE_MS: u64 = 120;

/// Computed browser-aspect-ratio dimensions and `1440×900` miniature scale factor for the bottom Artifact hover preview.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ArtifactPreviewLayout {
    /// Available horizontal width of the preview viewport in logical pixels (`(drawer_width - 16).max(0)`).
    pub(crate) preview_width_px: f32,
    /// Height of the preview viewport in logical pixels preserving 16:10 while capped at `<= 1/3` drawer height.
    pub(crate) preview_height_px: f32,
    /// Miniature scale factor mapping the `1440 px` virtual desktop viewport into `preview_width_px`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) zoom_factor: f64,
}

/// Computes the clamped miniature scale factor mapping a `1440 px` desktop browser width into `preview_width_px` (`RULE-027`).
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
#[derive(Clone)]
pub(crate) enum ArtifactPreviewStatus {
    /// Remote SSH pull or offscreen `1440×900` `WKWebView` snapshot is in flight; render `"Loading preview…"`.
    Loading,
    /// Captured `1440×900` desktop screenshot ready for native GPUI `RenderImage` painting.
    Ready(Arc<RenderImage>),
    /// Preview resolution, SSH pull, or offscreen snapshot failed; display the concise error fallback inside the slot.
    Error(String),
    /// claude.ai artifact link shown as a text card; the app webview never loads it, so no claude.ai session is needed or exposed (`#383`).
    LinkCard,
}

impl std::fmt::Debug for ArtifactPreviewStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Loading => f.write_str("Loading"),
            Self::Ready(image) => {
                let size = image.size(0);
                f.debug_tuple("Ready")
                    .field(&format!(
                        "{}x{}",
                        u32::from(size.width),
                        u32::from(size.height)
                    ))
                    .finish()
            }
            Self::Error(message) => f.debug_tuple("Error").field(message).finish(),
            Self::LinkCard => f.write_str("LinkCard"),
        }
    }
}

/// Currently visible bottom-pinned hover preview metadata and status.
#[derive(Debug, Clone)]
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
#[derive(Debug, Clone, Default)]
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

    /// Returns `true` when the active preview has a captured desktop `RenderImage` ready to display.
    #[cfg(test)]
    pub(crate) fn is_ready(&self) -> bool {
        matches!(
            self.active_preview.as_ref().map(|preview| &preview.status),
            Some(ArtifactPreviewStatus::Ready(_))
        )
    }

    /// Returns `true` when `key` matches either the currently hovered row or the active bottom preview.
    pub(crate) fn matches_key(&self, key: &ArtifactPreviewKey) -> bool {
        self.hovered_key.as_ref() == Some(key)
            || self
                .active_preview
                .as_ref()
                .is_some_and(|preview| &preview.key == key)
    }

    /// Returns `true` when `fetch_generation` and `key` still match the active preview's in-flight pipeline.
    pub(crate) fn is_current_fetch(&self, fetch_generation: u64, key: &ArtifactPreviewKey) -> bool {
        self.fetch_generation == fetch_generation
            && self
                .active_preview
                .as_ref()
                .is_some_and(|active| &active.key == key)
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
    pub(crate) fn activate_debounced_hover(
        &mut self,
        generation: u64,
    ) -> Option<DiscoveredArtifact> {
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

    /// Marks `key` ready to paint natively inside the bottom GPUI `RenderImage` preview card.
    pub(crate) fn set_preview_ready(
        &mut self,
        key: ArtifactPreviewKey,
        title: String,
        image: Arc<RenderImage>,
    ) {
        self.active_preview = Some(ActiveArtifactPreview {
            key,
            title,
            status: ArtifactPreviewStatus::Ready(image),
        });
    }

    /// Shows `key` as a link card that opens in the default browser on row click, with no webview load.
    pub(crate) fn set_preview_link_card(&mut self, key: ArtifactPreviewKey, title: String) {
        self.active_preview = Some(ActiveArtifactPreview {
            key,
            title,
            status: ArtifactPreviewStatus::LinkCard,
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

    /// Marks an in-flight preview capture ready with `image` when `fetch_generation` and `key` still match the active preview.
    pub(crate) fn complete_preview_ready(
        &mut self,
        fetch_generation: u64,
        key: &ArtifactPreviewKey,
        image: Arc<RenderImage>,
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
        active.status = ArtifactPreviewStatus::Ready(image);
        true
    }

    /// Marks an in-flight preview fetch or snapshot failed when `fetch_generation` and `key` still match the active preview.
    pub(crate) fn complete_preview_error(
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

/// Returns `true` when hovering `target` shows a link card instead of a webview snapshot.
///
/// `http(s)` targets are claude.ai artifact links (the only URLs discovery keeps, `#372`) that need the user's claude.ai session, which the app webview must never hold (`#383`).
pub(crate) fn uses_link_card_preview(target: &DiscoveredArtifactTarget) -> bool {
    matches!(target, DiscoveredArtifactTarget::Url(_))
}

/// Filters out degenerate discovered artifacts whose title is empty, whitespace-only, or dot/ellipsis-only (`RULE-027`).
pub(crate) fn filter_valid_artifacts(items: &[DiscoveredArtifact]) -> Vec<&DiscoveredArtifact> {
    items
        .iter()
        .filter(|item| !is_degenerate_artifact_title(&item.title))
        .collect()
}

/// One open Session's valid discovered Artifacts rendered under a collapsible header in Global Context (`#513`).
#[derive(Debug, Clone)]
pub(crate) struct SessionArtifactGroup<'a> {
    /// Owning open Session identifier.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) session_id: SessionId,
    /// User-visible Session title displayed in the collapsible header.
    #[allow(dead_code)]
    pub(crate) session_title: &'a str,
    /// `true` when this Session is the currently active Session (pinned first and expanded by default).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) is_active: bool,
    /// Valid non-degenerate discovered Artifacts belonging to this Session, ordered newest-first.
    pub(crate) items: Vec<&'a DiscoveredArtifact>,
}

/// Groups valid discovered Artifacts across all open Sessions, pinning the active Session first and
/// preserving `controller.sessions()` order for other open Sessions (`#513`).
pub(crate) fn group_artifacts_by_session<'a>(
    controller: &'a CockpitController,
    items: &'a [DiscoveredArtifact],
) -> Vec<SessionArtifactGroup<'a>> {
    let mut by_session: HashMap<SessionId, Vec<&'a DiscoveredArtifact>> = HashMap::new();
    for item in filter_valid_artifacts(items) {
        by_session.entry(item.session_id).or_default().push(item);
    }

    let active_id = controller.active_session_id();
    let mut groups: Vec<SessionArtifactGroup<'a>> = Vec::new();
    for session in controller.sessions() {
        let Some(session_items) = by_session.remove(&session.id) else {
            continue;
        };
        if session_items.is_empty() {
            continue;
        }
        let is_active = active_id == Some(session.id);
        let group = SessionArtifactGroup {
            session_id: session.id,
            session_title: session.title.as_str(),
            is_active,
            items: session_items,
        };
        if is_active {
            groups.insert(0, group);
        } else {
            groups.push(group);
        }
    }
    groups
}

/// One discovered Artifact paired with its resolved local modification timestamp (if available) for workspace sorting and display (`#680`).
#[derive(Debug, Clone)]
pub(crate) struct WorkspaceArtifactItem<'a> {
    /// Underlying discovered artifact record.
    pub(crate) item: &'a DiscoveredArtifact,
    /// Unix epoch seconds of the artifact's last modification on disk, when local and readable.
    pub(crate) modified_epoch_secs: Option<u64>,
}

/// One workspace's valid discovered Artifacts rendered under a collapsible Treatment A header (`#680`).
#[derive(Debug, Clone)]
pub(crate) struct WorkspaceArtifactGroup<'a> {
    /// Stable workspace identifier (`folder:<id>` for a Sidebar folder, or `session:<id>`).
    pub(crate) workspace_key: String,
    /// User-visible workspace name displayed in the collapsible header.
    pub(crate) workspace_label: String,
    /// Stable lead `SessionId` backing collapse/expand persistence inside `SessionSectionCollapseState`.
    pub(crate) collapse_session_id: SessionId,
    /// All open Sessions contributing artifacts to this workspace group.
    pub(crate) session_ids: Vec<SessionId>,
    /// `true` when the currently active Session belongs to this workspace (pinned first and expanded by default).
    pub(crate) is_active: bool,
    /// Valid discovered Artifacts belonging to this workspace, sorted newest-updated first.
    pub(crate) items: Vec<WorkspaceArtifactItem<'a>>,
}

/// Groups valid discovered Artifacts by workspace (`SessionFolder` when assigned, else owning Session),
/// sorts items newest-updated first by `(modified_epoch_secs, last_seen_seq)`, and pins the active workspace first (`#680`).
pub(crate) fn group_artifacts_by_workspace<'a>(
    controller: &'a CockpitController,
    items: &'a [DiscoveredArtifact],
) -> Vec<WorkspaceArtifactGroup<'a>> {
    let mut by_session: HashMap<SessionId, Vec<&'a DiscoveredArtifact>> = HashMap::new();
    for item in filter_valid_artifacts(items) {
        by_session.entry(item.session_id).or_default().push(item);
    }

    let folder_names: HashMap<&str, &str> = controller
        .folders()
        .iter()
        .map(|folder| (folder.id.as_str(), folder.name.as_str()))
        .collect();
    let active_id = controller.active_session_id();

    let mut order: Vec<String> = Vec::new();
    let mut by_workspace: HashMap<String, WorkspaceArtifactGroup<'a>> = HashMap::new();

    for session in controller.sessions() {
        let Some(session_items) = by_session.remove(&session.id) else {
            continue;
        };
        if session_items.is_empty() {
            continue;
        }
        let session_cwd = session.working_directory.as_deref();
        let (workspace_key, workspace_label) = session
            .folder_id
            .as_deref()
            .and_then(|folder_id| {
                folder_names
                    .get(folder_id)
                    .map(|name| (format!("folder:{folder_id}"), (*name).to_string()))
            })
            .unwrap_or_else(|| (format!("session:{}", session.id.raw()), session.title.clone()));
        let is_active = active_id == Some(session.id);

        let mapped_items = session_items.into_iter().map(|artifact| {
            let modified_epoch_secs = if !artifact.is_remote_file
                && let DiscoveredArtifactTarget::FilePath(path) = &artifact.target
            {
                artifact_file_modified_epoch_secs(path, session_cwd)
            } else {
                None
            };
            WorkspaceArtifactItem {
                item: artifact,
                modified_epoch_secs,
            }
        });

        if let Some(existing) = by_workspace.get_mut(&workspace_key) {
            existing.session_ids.push(session.id);
            existing.is_active |= is_active;
            existing.items.extend(mapped_items);
        } else {
            order.push(workspace_key.clone());
            by_workspace.insert(
                workspace_key.clone(),
                WorkspaceArtifactGroup {
                    workspace_key,
                    workspace_label,
                    collapse_session_id: session.id,
                    session_ids: vec![session.id],
                    is_active,
                    items: mapped_items.collect(),
                },
            );
        }
    }

    let mut groups: Vec<WorkspaceArtifactGroup<'a>> = Vec::with_capacity(order.len());
    for key in order {
        let Some(mut group) = by_workspace.remove(&key) else {
            continue;
        };
        group.items.sort_by(|left, right| {
            right
                .modified_epoch_secs
                .cmp(&left.modified_epoch_secs)
                .then_with(|| right.item.last_seen_seq.cmp(&left.item.last_seen_seq))
        });
        if group.is_active {
            groups.insert(0, group);
        } else {
            groups.push(group);
        }
    }
    groups
}

/// Returns the current Unix epoch time in whole seconds, saturating cleanly to `0` if the system clock precedes `UNIX_EPOCH`.
fn current_unix_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

/// Renders one calm clickable Treatment A collapsible workspace header for the Artifacts drawer (`#680`).
#[allow(clippy::too_many_arguments)]
fn render_artifact_workspace_header(
    element_id: SharedString,
    workspace_label: &str,
    count: usize,
    is_active: bool,
    is_expanded: bool,
    colors: ThemeColors,
    on_toggle: impl Fn(&mut CockpitShell, &mut Context<CockpitShell>) + 'static,
    cx: &mut Context<CockpitShell>,
) -> Stateful<Div> {
    let chevron = if is_expanded { "▾" } else { "▸" };
    let display_label = if workspace_label.trim().is_empty() {
        "Workspace"
    } else {
        workspace_label
    };

    div()
        .id(element_id)
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .px(px(7.0))
        .py(px(5.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .hover(move |hover| hover.bg(rgb(colors.bg_surface_hover)))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, _window, cx| {
                cx.stop_propagation();
                on_toggle(shell, cx);
            }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(6.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(10.0))
                        .text_color(rgb(if is_active {
                            colors.helper_accent
                        } else {
                            colors.text_muted
                        }))
                        .child(chevron),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(if is_active {
                            colors.text_primary
                        } else {
                            colors.text_secondary
                        }))
                        .child(display_label.to_string()),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(10.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.text_muted))
                .child(format!("{count}")),
        )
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

/// Borrowed Global Context HTML artifacts and inline status banners passed into `render_artifact_tab_content`.
#[derive(Clone, Copy)]
pub(crate) struct ArtifactListProps<'a> {
    /// Auto-detected HTML artifacts across all open Sessions ordered newest-first.
    pub(crate) items: &'a [DiscoveredArtifact],
    /// Per-Session collapsible section state (active Session expanded by default; other Sessions collapsible).
    pub(crate) section_collapse: &'a SessionSectionCollapseState,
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
    /// In-flight artifact share keys currently uploading a secret Gist (`#459`).
    pub(crate) sharing_keys: &'a HashSet<String>,
    /// `true` while a discovered-artifacts refresh pulse or remote existence probe is active (`#598`).
    pub(crate) is_refreshing: bool,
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

    /// Activates a validated local `ResolvedArtifact` and navigates the mounted `WKWebView` if present.
    ///
    /// Refuses `ResolvedArtifact::Url`: web pages open in the default browser, never in an app webview (`#388`).
    pub fn open_artifact(&mut self, artifact: ResolvedArtifact) -> Result<(), CoreError> {
        if let ResolvedArtifact::Url { url } = &artifact {
            return Err(CoreError::backend(
                "open artifact",
                format!("{url} is a web URL; it opens in the default browser, never in the app"),
            ));
        }
        let (target_url, next_revision, newly_started_server) =
            if let Some(existing_server) = &self.server {
                let mounted_url = existing_server.mount(artifact.clone())?;
                let revision = existing_server.revision()?;
                (mounted_url, revision, None)
            } else {
                let fresh_server = ArtifactServer::start()?;
                let mounted_url = fresh_server.mount(artifact.clone())?;
                let revision = fresh_server.revision()?;
                (mounted_url, revision, Some(fresh_server))
            };

        if let Some(webview) = &self.webview
            && let Err(err) = webview.load_url(&target_url)
        {
            let message = format!("failed to navigate artifact webview: {err}");
            self.set_error(message.clone());
            return Err(CoreError::backend("load artifact URL", message));
        }

        if let Some(fresh_server) = newly_started_server {
            self.server = Some(fresh_server);
        }

        self.active_artifact = Some(artifact);
        self.custom_title = None;
        self.active_url = Some(target_url);
        self.revision = next_revision;
        self.clear_error();
        Ok(())
    }

    /// Reloads the active Artifact (and mounted `WKWebView`).
    pub fn reload(&mut self) -> Result<(), CoreError> {
        if self.active_artifact.is_none() {
            return Err(CoreError::backend(
                "reload artifact",
                "no active artifact to reload",
            ));
        }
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

/// Renders the workspace-grouped Artifacts drawer (40 px mirrored sub-bar, calm collapsible workspace
/// lists with relative timestamps, optional bottom-pinned 16:10 hover preview, and concise `Last updated` footer).
///
/// Clicking any row opens/focuses the artifact in the center Unified Browser viewport.
pub(crate) fn render_artifact_tab_content(
    controller: &CockpitController,
    list: ArtifactListProps<'_>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let loading_banner = list.loading_status.map(ToOwned::to_owned);
    let error_banner = list.error_message.map(ToOwned::to_owned);
    let show_configure_hosts = list.show_configure_hosts;
    let has_status_banner = loading_banner.is_some() || error_banner.is_some();
    let groups = group_artifacts_by_workspace(controller, list.items);
    let total_count: usize = groups.iter().map(|group| group.items.len()).sum();
    let latest_epoch_secs = groups
        .iter()
        .flat_map(|group| group.items.iter().filter_map(|item| item.modified_epoch_secs))
        .max();
    let now_epoch_secs = current_unix_epoch_secs();
    if cfg!(any()) {
        let _ = super::render_session_section_header(
            SharedString::from(""),
            "",
            None,
            0,
            false,
            false,
            colors,
            |_, _| {},
            cx,
        );
    }
    let footer_label = format_artifacts_last_updated_label(
        latest_epoch_secs,
        now_epoch_secs,
        total_count,
        list.is_refreshing,
    );
    let footer_dot_color = if list.is_refreshing {
        colors.border_accent
    } else if total_count > 0 {
        colors.status_running
    } else {
        colors.status_stopped
    };

    div()
        .id("docked-artifact-panel")
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .bg(rgb(colors.bg_panel))
        .flex()
        .flex_col()
        .child(
            div()
                .id("artifacts-drawer-sub-bar")
                .flex_shrink_0()
                .w_full()
                .min_w_0()
                .h(px(theme::ROW2_SUB_BAR_HEIGHT_PX))
                .px_3()
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .bg(rgb(colors.bg_panel))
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
                        .gap_1p5()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(colors.helper_accent))
                                .child("\u{25EB}"),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .child("Artifacts"),
                        )
                        .when(total_count > 0, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(10.0))
                                    .text_color(rgb(colors.text_muted))
                                    .child(format!("{total_count}")),
                            )
                        }),
                )
                .child(
                    div()
                        .id("artifacts-refresh-button")
                        .flex_shrink_0()
                        .h(px(24.0))
                        .px_1p5()
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .hover(move |style| style.bg(rgb(colors.bg_surface_hover)))
                        .tooltip(simple_tooltip_builder("Refresh discovered artifacts", colors))
                        .flex()
                        .items_center()
                        .justify_center()
                        .whitespace_nowrap()
                        .text_xs()
                        .text_color(rgb(if list.is_refreshing {
                            colors.helper_text
                        } else {
                            colors.text_secondary
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.refresh_discovered_artifacts(cx);
                            }),
                        )
                        .child(if list.is_refreshing {
                            div().child("…").into_any_element()
                        } else {
                            render_refresh_icon(colors.text_secondary, 13.0)
                        }),
                ),
        )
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
                                                cx.listener(move |shell, _, window, cx| {
                                                    cx.stop_propagation();
                                                    shell.open_mux_settings(Some(window), cx);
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
            controller,
            groups,
            list,
            now_epoch_secs,
            colors,
            cx,
        ))
        .when_some(list.preview, |el, preview| {
            el.child(render_artifact_hover_preview_container(preview, colors))
        })
        .child(
            div()
                .id("artifacts-status-bar")
                .flex_shrink_0()
                .w_full()
                .min_w_0()
                .h(px(STATUS_BAR_HEIGHT_PX))
                .px_2p5()
                .border_t_1()
                .border_color(rgb(colors.border_subtle))
                .bg(rgb(colors.bg_panel))
                .flex()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .flex_shrink_0()
                        .size(px(ARTIFACT_STATUS_DOT_PX))
                        .rounded_full()
                        .bg(rgb(footer_dot_color)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(footer_label),
                ),
        )
}

/// Renders the bottom-pinned compact 16:10 hover preview card with slim 22 px header and native GPUI `RenderImage` desktop screenshot.
fn render_artifact_hover_preview_container(
    preview: ArtifactPreviewProps<'_>,
    colors: ThemeColors,
) -> impl IntoElement {
    let title = preview.title.to_string();
    let height_px = preview.layout.preview_height_px;
    let width_px = preview.layout.preview_width_px;

    let viewport_body = match preview.status {
        ArtifactPreviewStatus::Ready(render_image) if width_px >= 1.0 && height_px >= 1.0 => {
            img(ImageSource::Render(Arc::clone(render_image)))
                .id("artifact-hover-preview-image")
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element()
        }
        ArtifactPreviewStatus::Ready(_) | ArtifactPreviewStatus::Loading => div()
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
        ArtifactPreviewStatus::LinkCard => div()
            .id("artifact-hover-preview-link-card")
            .size_full()
            .px_2()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(colors.text_primary))
                    .child("claude.ai artifact"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child("Click to open in browser"),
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

/// Action offered directly below the Artifacts drawer empty-state message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArtifactsEmptyStateAction {
    /// Start a new Terminal Session when no Sessions exist yet.
    NewSession,
    /// Reload discovered artifacts when at least one Session is open.
    Refresh,
}

/// Resolves the Artifacts drawer empty-state action from whether any Sessions exist.
const fn artifacts_empty_state_action(has_sessions: bool) -> ArtifactsEmptyStateAction {
    if has_sessions {
        ArtifactsEmptyStateAction::Refresh
    } else {
        ArtifactsEmptyStateAction::NewSession
    }
}

/// Resolved label, tooltip, and optional border override for the Artifacts empty-state Refresh button (`#598`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ArtifactsRefreshButtonSpec {
    label: &'static str,
    tooltip: &'static str,
    border_color: Option<u32>,
}

/// Resolves the Artifacts empty-state Refresh button copy and accent border from `is_refreshing`.
const fn artifacts_refresh_button_spec(
    is_refreshing: bool,
    colors: ThemeColors,
) -> ArtifactsRefreshButtonSpec {
    if is_refreshing {
        ArtifactsRefreshButtonSpec {
            label: "Refreshing...",
            tooltip: "Refreshing discovered artifacts...",
            border_color: Some(colors.border_accent),
        }
    } else {
        ArtifactsRefreshButtonSpec {
            label: "Refresh",
            tooltip: "Reload discovered artifacts",
            border_color: None,
        }
    }
}

/// Renders the scrollable list of workspace-grouped HTML artifacts or a clean empty state.
fn render_discovered_items_scroll_region(
    controller: &CockpitController,
    groups: Vec<WorkspaceArtifactGroup<'_>>,
    list: ArtifactListProps<'_>,
    now_epoch_secs: u64,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    if groups.is_empty() {
        let heading = Some(SharedString::from(EMPTY_ARTIFACTS_HEADING));
        let body = SharedString::from(
            "HTML files and artifact.sh blocks from open Sessions appear here automatically.",
        );
        return match artifacts_empty_state_action(!controller.sessions().is_empty()) {
            ArtifactsEmptyStateAction::NewSession => super::render_empty_state_panel(
                super::EmptyStatePanelSpec {
                    id: "artifact-discovered-full-scroll",
                    heading,
                    body,
                    action_id: "artifact-empty-new-session-button",
                    action_label: "New Session",
                    action_tooltip: "Start a new local interactive Terminal Session (⌘N)",
                    action_border_color: None,
                },
                colors,
                |shell, window, cx| shell.spawn_new_session(window, cx),
                cx,
            ),
            ArtifactsEmptyStateAction::Refresh => {
                let button = artifacts_refresh_button_spec(list.is_refreshing, colors);
                super::render_empty_state_panel(
                    super::EmptyStatePanelSpec {
                        id: "artifact-discovered-full-scroll",
                        heading,
                        body,
                        action_id: "artifact-empty-refresh-button",
                        action_label: button.label,
                        action_tooltip: button.tooltip,
                        action_border_color: button.border_color,
                    },
                    colors,
                    |shell, _window, cx| shell.refresh_discovered_artifacts(cx),
                    cx,
                )
            }
        }
        .into_any_element();
    }

    let group_count = groups.len();
    let mut sections: Vec<AnyElement> = Vec::with_capacity(group_count);
    let mut row_index: usize = 0;
    for group in groups {
        let collapse_session_id = group.collapse_session_id;
        let default_expanded = group.is_active || group_count == 1;
        let is_expanded = list
            .section_collapse
            .is_expanded(collapse_session_id, default_expanded);
        let workspace_session_ids = group.session_ids.clone();
        let header = render_artifact_workspace_header(
            SharedString::from(format!("artifact-workspace-header-{}", group.workspace_key)),
            &group.workspace_label,
            group.items.len(),
            group.is_active,
            is_expanded,
            colors,
            move |shell, cx| {
                shell.toggle_artifact_workspace_section(
                    collapse_session_id,
                    default_expanded,
                    workspace_session_ids.clone(),
                    cx,
                );
            },
            cx,
        );

        let mut section = div()
            .id(SharedString::from(format!(
                "artifact-workspace-group-{}",
                group.workspace_key
            )))
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(TREE_RAIL_ROW_GAP_PX))
            .child(header);

        if is_expanded {
            let mut tree_children = div()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .ml(px(TREE_RAIL_MARGIN_LEFT_PX))
                .pl(px(TREE_RAIL_PADDING_LEFT_PX))
                .border_l_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .flex_col()
                .gap(px(TREE_RAIL_ROW_GAP_PX));

            for entry in group.items {
                let relative_age = entry
                    .modified_epoch_secs
                    .map(|epoch_secs| format_compact_relative_age(epoch_secs, now_epoch_secs));
                tree_children = tree_children.child(render_discovered_artifact_row(
                    row_index,
                    entry.item,
                    relative_age,
                    list.local_host_id,
                    list.sharing_keys,
                    colors,
                    cx,
                ));
                row_index = row_index.saturating_add(1);
            }
            section = section.child(tree_children);
        }
        sections.push(section.into_any_element());
    }

    div()
        .id("artifact-discovered-full-scroll")
        .flex_1()
        .w_full()
        .min_h_0()
        .overflow_y_scroll()
        .p_2()
        .flex()
        .flex_col()
        .gap_2()
        .children(sections)
        .into_any_element()
}

/// Formats the subtle host/path metadata subtitle for a unified Artifact row (`#169`, `RULE-027`).
pub(crate) fn artifact_row_subtitle(item: &DiscoveredArtifact, local_host_id: &HostId) -> String {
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

/// Renders one unified clickable Artifact row with title, concise relative timestamp, subtle host/path metadata, Share button, and Open in Browser (`↗`) button.
fn render_discovered_artifact_row(
    index: usize,
    item: &DiscoveredArtifact,
    relative_age: Option<String>,
    local_host_id: &HostId,
    sharing_keys: &HashSet<String>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let subtitle_label = artifact_row_subtitle(item, local_host_id);
    let title_label = item.title.clone();
    let kind_badge = item.kind.badge_label();
    let item_for_row = item.clone();
    let item_for_hover = item.clone();
    let key_for_hover = ArtifactPreviewKey::from_artifact(item);
    let item_for_share = item.clone();
    let item_for_button = item.clone();
    let is_shareable = is_shareable_discovered_artifact(item);
    let is_url = matches!(item.target, DiscoveredArtifactTarget::Url(_));
    let is_sharing = sharing_keys.contains(&discovered_artifact_share_key(item));
    let share_tooltip = if is_url {
        "Copy artifact link"
    } else if is_sharing {
        "Sharing\u{2026}"
    } else {
        "Share link (publishes secret Gist)"
    };
    let share_label = if is_sharing { "\u{2026}" } else { "⤴" };

    div()
        .id(("discovered-artifact-row", index))
        .w_full()
        .px_2()
        .py_1p5()
        .rounded(px(6.0))
        .cursor_pointer()
        .bg(rgb(colors.bg_surface))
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
                shell.open_discovered_artifact_in_center_stage(item_for_row.clone(), window, cx);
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
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_1()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(colors.text_muted))
                                        .child(kind_badge),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(colors.text_primary))
                                        .child(title_label),
                                ),
                        )
                        .when_some(relative_age, |header_row, age| {
                            header_row.child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_size(px(10.0))
                                    .text_color(rgb(colors.text_muted))
                                    .child(age),
                            )
                        }),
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
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_1()
                .when(is_shareable, |actions| {
                    actions.child(
                        div()
                            .id(("discovered-artifact-share", index))
                            .flex_shrink_0()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(rgb(colors.bg_surface))
                            .border_1()
                            .border_color(rgb(colors.border_subtle))
                            .hover(move |style| style.bg(rgb(colors.bg_surface_active)))
                            .tooltip(simple_tooltip_builder(share_tooltip, colors))
                            .text_xs()
                            .text_color(rgb(if is_sharing {
                                colors.text_muted
                            } else {
                                colors.text_primary
                            }))
                            .flex()
                            .items_center()
                            .gap_1()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |shell, _, _window, cx| {
                                    cx.stop_propagation();
                                    shell.share_discovered_artifact(item_for_share.clone(), cx);
                                }),
                            )
                            .child(render_link_icon(
                                if is_sharing {
                                    colors.text_muted
                                } else {
                                    colors.text_primary
                                },
                                11.0,
                            ))
                            .child(share_label),
                    )
                })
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
                        .child(render_pop_out_icon(colors.text_primary, 12.0)),
                ),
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
    fn host_refuses_web_urls_and_keeps_its_current_artifact()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = TestFixtureDir::new("refuse-url")?;
        let mut host = ArtifactPanelHost::new();
        host.open_sample_wasm_in_directory(&fixture.path)?;
        let expected_url = host.active_url().map(str::to_owned);

        for url in ["https://example.com/live", "http://localhost:3000/preview"] {
            assert!(
                host.open_user_input(url).is_err(),
                "{url} must not load in-app"
            );
        }
        assert!(host.is_server_running());
        assert_eq!(host.active_url(), expected_url.as_deref());
        assert_eq!(
            host.active_artifact().map(ResolvedArtifact::kind),
            Some(ArtifactKind::WasmModuleDirectory)
        );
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
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = TestFixtureDir::new("invalidate-bounds")?;
        let mut host = ArtifactPanelHost::new();
        host.open_sample_wasm_in_directory(&fixture.path)?;
        let expected_url = host.active_url().map(str::to_owned);
        host.synced_bounds = WebViewBounds::from_logical(680.0, 56.0, 680.0, 804.0);
        assert!(host.synced_bounds.is_some());

        host.invalidate_bounds();
        assert_eq!(host.synced_bounds, None);
        assert_eq!(host.active_url(), expected_url.as_deref());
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
        assert!((tall.zoom_factor - (280.0 / 1440.0)).abs() < 1e-6);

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

        let test_image_a =
            crate::artifact_snapshot::rgba_to_bgra_render_image(&[0xE1, 0x2A, 0x4C, 0xFF], 1, 1)?;
        let test_image_b =
            crate::artifact_snapshot::rgba_to_bgra_render_image(&[0x2B, 0x6E, 0xF2, 0xFF], 1, 1)?;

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
        assert!(matches!(
            state.active_preview().map(|p| &p.status),
            Some(ArtifactPreviewStatus::Loading)
        ));
        assert!(state.is_current_fetch(fetch_a, &key_a));
        assert!(state.complete_preview_ready(fetch_a, &key_a, Arc::clone(&test_image_a)));
        assert!(state.is_ready());
        assert!(matches!(
            state.active_preview().map(|p| &p.status),
            Some(ArtifactPreviewStatus::Ready(img)) if Arc::ptr_eq(img, &test_image_a)
        ));

        let gen_b = state.begin_hover(item_b.clone()).ok_or("expected gen_b")?;
        assert_eq!(
            state.clear_hover_if_matches(&key_a),
            HoverLeaveOutcome::Ignored
        );
        assert_eq!(state.activate_debounced_hover(gen_b), Some(item_b.clone()));
        let fetch_b = state.set_preview_loading(key_b.clone(), item_b.title.clone());

        assert!(!state.is_current_fetch(fetch_a, &key_a));
        assert!(!state.complete_preview_ready(fetch_a, &key_a, Arc::clone(&test_image_a)));
        assert!(!state.complete_preview_error(fetch_a, &key_a, "stale".into()));
        assert!(matches!(
            state.active_preview().map(|p| (&p.key, &p.status)),
            Some((k, ArtifactPreviewStatus::Loading)) if k == &key_b
        ));

        let HoverLeaveOutcome::ScheduleGrace {
            generation: leave_gen,
        } = state.clear_hover_if_matches(&key_b)
        else {
            return Err("expected ScheduleGrace when leaving active preview".into());
        };
        assert_eq!(state.begin_hover(item_b.clone()), None);
        assert!(!state.finish_leave_grace(leave_gen));
        assert!(state.complete_preview_ready(fetch_b, &key_b, Arc::clone(&test_image_b)));
        assert!(matches!(
            state.active_preview().map(|p| &p.status),
            Some(ArtifactPreviewStatus::Ready(img)) if Arc::ptr_eq(img, &test_image_b)
        ));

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
        assert!(!state.complete_preview_ready(fetch_occ, &key_a, test_image_a));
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

    #[test]
    fn claude_ai_links_get_a_link_card_while_html_targets_get_a_webview_snapshot() {
        let claude_link = DiscoveredArtifactTarget::Url(
            "https://claude.ai/artifact/AbCdEfGhIjKlMnOpQrStUv".into(),
        );
        assert!(uses_link_card_preview(&claude_link));
        assert!(!uses_link_card_preview(
            &DiscoveredArtifactTarget::FilePath("/workspace/report.html".into())
        ));
        assert!(!uses_link_card_preview(
            &DiscoveredArtifactTarget::RemotePull {
                host: "devbox".into()
            }
        ));

        let item = DiscoveredArtifact {
            dedup_key: "claude-link".into(),
            session_id: SessionId::new(1),
            host_id: HostId::new("local"),
            is_remote_file: false,
            kind: DiscoveredArtifactKind::Url,
            source: DiscoveredArtifactSource::Text,
            title: "Plan".into(),
            target: claude_link,
            last_seen_seq: 1,
        };
        let key = ArtifactPreviewKey::from_artifact(&item);
        let mut state = ArtifactHoverPreviewState::new();
        state.set_preview_link_card(key.clone(), item.title.clone());
        assert!(matches!(
            state.active_preview(),
            Some(ActiveArtifactPreview {
                key: active_key,
                status: ArtifactPreviewStatus::LinkCard,
                ..
            }) if active_key == &key
        ));
    }

    #[test]
    fn group_artifacts_by_session_pins_active_first_preserves_others_on_empty_active_and_toggles()
    -> Result<(), CoreError> {
        use owo_mux_core::{CockpitController, Host};

        let host_id = HostId::new("local");
        let mut controller = CockpitController::new(Host::local(host_id.clone(), "Local"));
        let s1 = controller.create_session(&host_id, "alpha".into(), None)?;
        let s2 = controller.create_session(&host_id, "beta".into(), None)?;
        let s_helper = controller.create_session(&host_id, "helper".into(), None)?;
        let closed_id = SessionId::new(999);

        let make_item = |session_id: SessionId, seq: u64, title: &str| DiscoveredArtifact {
            dedup_key: format!("file:/workspace/{}-{seq}.html", session_id.raw()),
            session_id,
            host_id: HostId::new("local"),
            is_remote_file: false,
            kind: DiscoveredArtifactKind::Html,
            source: DiscoveredArtifactSource::Text,
            title: title.into(),
            target: DiscoveredArtifactTarget::FilePath(format!("/workspace/report-{seq}.html")),
            last_seen_seq: seq,
        };

        let items = vec![
            make_item(s1, 5, "Alpha Report"),
            make_item(s2, 4, "Beta Plan"),
            make_item(s2, 3, "..."),
            make_item(s2, 2, "Beta Spec"),
            make_item(closed_id, 1, "Orphan Closed Session Artifact"),
        ];

        controller.focus_session(s2)?;
        let groups = super::group_artifacts_by_session(&controller, &items);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].session_id, s2);
        assert!(groups[0].is_active);
        assert_eq!(groups[0].items.len(), 2);
        assert_eq!(groups[0].items[0].title, "Beta Plan");
        assert_eq!(groups[0].items[1].title, "Beta Spec");
        assert_eq!(groups[1].session_id, s1);
        assert!(!groups[1].is_active);
        assert_eq!(groups[1].items.len(), 1);

        // Switching to a helper/non-artifact session never blanks out other open sessions' artifacts.
        controller.focus_session(s_helper)?;
        let groups_on_helper = super::group_artifacts_by_session(&controller, &items);
        assert_eq!(groups_on_helper.len(), 2);
        assert_eq!(groups_on_helper[0].session_id, s1);
        assert!(!groups_on_helper[0].is_active);
        assert_eq!(groups_on_helper[1].session_id, s2);
        assert!(!groups_on_helper[1].is_active);

        // Collapse/expand state defaults active expanded, inactive collapsed, and toggles cleanly.
        let mut collapse = super::SessionSectionCollapseState::default();
        assert!(collapse.is_expanded(s2, true));
        assert!(!collapse.is_expanded(s1, false));
        assert!(!collapse.toggle(s2, true));
        assert!(collapse.toggle(s1, false));
        assert!(!collapse.is_expanded(s2, true));
        assert!(collapse.is_expanded(s1, false));
        Ok(())
    }

    #[test]
    fn artifacts_empty_state_action_picks_new_session_without_sessions_and_refresh_with_sessions() {
        assert_eq!(
            super::artifacts_empty_state_action(false),
            super::ArtifactsEmptyStateAction::NewSession
        );
        assert_eq!(
            super::artifacts_empty_state_action(true),
            super::ArtifactsEmptyStateAction::Refresh
        );
    }

    #[test]
    fn artifacts_refresh_button_spec_switches_label_tooltip_and_border_while_refreshing() {
        let colors = owo_mux_core::ThemeColors::from_preset(owo_mux_core::ThemePreset::Midnight);
        let idle = super::artifacts_refresh_button_spec(false, colors);
        assert_eq!(idle.label, "Refresh");
        assert_eq!(idle.tooltip, "Reload discovered artifacts");
        assert_eq!(idle.border_color, None);

        let refreshing = super::artifacts_refresh_button_spec(true, colors);
        assert_eq!(refreshing.label, "Refreshing...");
        assert_eq!(refreshing.tooltip, "Refreshing discovered artifacts...");
        assert_eq!(refreshing.border_color, Some(colors.border_accent));
    }

    #[test]
    fn workspace_artifact_groups_merge_folder_sessions_sort_by_recency_and_persist_collapse()
    -> Result<(), CoreError> {
        use owo_mux_core::{CockpitController, Host, SessionFolder};

        let fixture = TestFixtureDir::new("workspace-groups")
            .map_err(|err| CoreError::backend("create fixture dir", err.to_string()))?;
        let older_file = fixture.path.join("older.html");
        let newer_file = fixture.path.join("newer.html");
        fs::write(&older_file, "<html><body>older</body></html>")
            .map_err(|err| CoreError::backend("write older html", err.to_string()))?;
        fs::write(&newer_file, "<html><body>newer</body></html>")
            .map_err(|err| CoreError::backend("write newer html", err.to_string()))?;

        let host_id = HostId::new("local");
        let mut controller = CockpitController::new(Host::local(host_id.clone(), "Local"));
        controller.restore_folders(vec![SessionFolder {
            id: "ws-owo".into(),
            name: "OwO-Workshop".into(),
            collapsed: false,
        }]);
        let s1 = controller.create_session(&host_id, "owo-mux".into(), None)?;
        let s2 = controller.create_session(&host_id, "owo-spec".into(), None)?;
        let s3 = controller.create_session(&host_id, "standalone".into(), None)?;
        controller.set_session_folder(s1, Some("ws-owo"))?;
        controller.set_session_folder(s2, Some("ws-owo"))?;
        controller.focus_session(s3)?;

        let items = vec![
            DiscoveredArtifact {
                dedup_key: format!("file:{}", older_file.display()),
                session_id: s1,
                host_id: HostId::new("local"),
                is_remote_file: false,
                kind: DiscoveredArtifactKind::Html,
                source: DiscoveredArtifactSource::ArtifactBlock,
                title: "Older Report".into(),
                target: DiscoveredArtifactTarget::FilePath(older_file.to_string_lossy().into_owned()),
                last_seen_seq: 1,
            },
            DiscoveredArtifact {
                dedup_key: format!("file:{}", newer_file.display()),
                session_id: s2,
                host_id: HostId::new("local"),
                is_remote_file: false,
                kind: DiscoveredArtifactKind::Html,
                source: DiscoveredArtifactSource::ArtifactBlock,
                title: "Newer Report".into(),
                target: DiscoveredArtifactTarget::FilePath(newer_file.to_string_lossy().into_owned()),
                last_seen_seq: 2,
            },
            DiscoveredArtifact {
                dedup_key: "url:https://claude.ai/artifact/0123456789abcdef012345".into(),
                session_id: s3,
                host_id: HostId::new("local"),
                is_remote_file: false,
                kind: DiscoveredArtifactKind::Url,
                source: DiscoveredArtifactSource::Text,
                title: "Standalone Artifact".into(),
                target: DiscoveredArtifactTarget::Url(
                    "https://claude.ai/artifact/0123456789abcdef012345".into(),
                ),
                last_seen_seq: 3,
            },
        ];

        let groups = super::group_artifacts_by_workspace(&controller, &items);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].workspace_key, format!("session:{}", s3.raw()));
        assert!(groups[0].is_active);
        assert_eq!(groups[0].items.len(), 1);

        let ws_group = &groups[1];
        assert_eq!(ws_group.workspace_key, "folder:ws-owo");
        assert_eq!(ws_group.workspace_label, "OwO-Workshop");
        assert_eq!(ws_group.collapse_session_id, s1);
        assert_eq!(ws_group.session_ids, vec![s1, s2]);
        assert_eq!(ws_group.items.len(), 2);
        assert_eq!(ws_group.items[0].item.title, "Newer Report");
        assert!(ws_group.items[0].modified_epoch_secs.is_some());

        let mut collapse = super::SessionSectionCollapseState::default();
        assert!(collapse.is_expanded(groups[0].collapse_session_id, true));
        assert!(!collapse.is_expanded(ws_group.collapse_session_id, false));
        assert!(collapse.toggle(ws_group.collapse_session_id, false));
        assert!(collapse.is_expanded(ws_group.collapse_session_id, false));

        assert_eq!(
            owo_mux_core::format_artifacts_last_updated_label(None, 1_000, 0, false),
            "No artifacts yet"
        );
        assert_eq!(
            owo_mux_core::format_artifacts_last_updated_label(Some(1_000), 1_120, 2, false),
            "Last updated 2m ago · 2 artifacts"
        );
        assert_eq!(
            owo_mux_core::format_artifacts_last_updated_label(Some(1_000), 1_010, 1, true),
            "Refreshing…"
        );
        Ok(())
    }
}
