use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    Context, Div, FontWeight, ImageSource, MouseButton, SharedString, Task, Window, div, img,
    prelude::*, px, relative, rgb, rgba,
};
use owo_mux_core::{
    AgentRegistry, BUILTIN_AGENT_IDS, CockpitController, ContextUsageLevel, DispatchPlan,
    DispatchRequest, GroupedTicket, GroupedTickets, HostId, HostKind, KanbanBoardColumns,
    KanbanTicket, NEEDS_INFO_LABEL, NEEDS_TRIAGE_LABEL, READY_FOR_AGENT_LABEL,
    READY_FOR_HUMAN_LABEL, RelativeSyncAgeBucket, RepoSlug, RunbookPopoverStep,
    RunbookProgressPopoverView, RunbookStepProgress, RunbookStepStatus, Session, SessionId,
    SessionStatus, TICKET_SPINNER_FRAME_DURATION_MS, ThemeColors, TicketFilter, TicketId,
    TicketRecord, TicketSource, TicketStageTone, TicketSyncPhase, TicketsConfig,
    TicketsStatusBarInput, TicketsStatusBarView, TicketsStatusTone, group_tickets,
    is_safe_openable_url,
    merge_watched_repos, parse_runbook_step_label, plan_worktree_dispatch_with_registry,
    project_kanban_columns, project_runbook_progress_popover, project_ticket_status_bar,
    project_tickets_status_bar, relative_sync_age_bucket, resolve_default_agent,
};

use crate::cockpit_shell::CockpitShell;
use crate::gh_tickets::GhTicketSource;
use crate::panels::buddies_sliver::resolve_buddy_sprite_source;
use crate::panels::{
    BuddiesSliverState, context_usage_color, simple_tooltip_builder, status_color,
};
use crate::theme;

/// One dynamically populated agent selector pill displayed in the Dispatch launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DispatchAgentPillEntry {
    /// Profile identifier or ad-hoc command string passed to `select_dispatch_agent`.
    pub(crate) id: String,
    /// `true` when this pill matches the launcher's currently selected agent.
    pub(crate) selected: bool,
    /// `true` when this agent's executable was found on local `PATH` (or at its explicit path).
    pub(crate) installed: bool,
    /// `true` when this profile was custom-configured under `[agents.<id>]` in `mux.toml`.
    pub(crate) custom_configured: bool,
}

/// Unix execute permission bitmask (`user | group | other` = `0o111`) checked when probing local agent binaries (`PROG-051`).
#[cfg(unix)]
const UNIX_EXECUTE_MASK: u32 = 0o111;

/// Standard macOS fallback binary directories checked after `$PATH` so Finder/Dock `.app` launches
/// (which inherit only `/usr/bin:/bin:/usr/sbin:/sbin`) still discover Homebrew installs (`PROG-051`).
const MACOS_FALLBACK_AGENT_PATH_DIRS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

/// Returns `true` when `path` is an existing regular file with any Unix execute bit (`UNIX_EXECUTE_MASK`) set.
fn is_executable_command_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        metadata.permissions().mode() & UNIX_EXECUTE_MASK != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Pure filesystem check returning the set of profile IDs in `registry` whose `command` is executable
/// inside non-empty `path_dirs` (or directly at `command` when `command` contains a path separator).
pub(crate) fn detect_installed_agents_in_dirs(
    registry: &AgentRegistry,
    path_dirs: &[PathBuf],
) -> HashSet<String> {
    let mut installed = HashSet::new();
    for profile in registry.profiles() {
        let cmd = profile.command.trim();
        if cmd.is_empty() {
            continue;
        }
        let found = if cmd.contains('/') {
            is_executable_command_file(Path::new(cmd))
        } else {
            path_dirs
                .iter()
                .filter(|dir| !dir.as_os_str().is_empty())
                .any(|dir| is_executable_command_file(&dir.join(cmd)))
        };
        if found {
            installed.insert(profile.id.clone());
        }
    }
    installed
}

/// Scans the current process `PATH` plus `$HOME/.local/bin`, `/opt/homebrew/bin`, and `/usr/local/bin`
/// (zero subprocesses) to detect which `registry` agents are installed locally even on GUI `.app` launches.
pub(crate) fn detect_installed_agents(registry: &AgentRegistry) -> HashSet<String> {
    let mut path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|raw| {
            std::env::split_paths(&raw)
                .filter(|dir| !dir.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        let local_bin = PathBuf::from(home).join(".local").join("bin");
        if !path_dirs.contains(&local_bin) {
            path_dirs.push(local_bin);
        }
    }
    for fallback in MACOS_FALLBACK_AGENT_PATH_DIRS {
        let fallback_dir = PathBuf::from(fallback);
        if !path_dirs.contains(&fallback_dir) {
            path_dirs.push(fallback_dir);
        }
    }
    detect_installed_agents_in_dirs(registry, &path_dirs)
}

/// Builds the ordered list of Dispatch launcher agent pills dynamically from `registry`
/// (highlighting installed and custom-configured profiles, and appending any ad-hoc `selected_agent`).
pub(crate) fn dispatch_agent_pill_entries(
    registry: &AgentRegistry,
    installed_agents: &HashSet<String>,
    selected_agent: &str,
) -> Vec<DispatchAgentPillEntry> {
    let mut entries: Vec<DispatchAgentPillEntry> = registry
        .profiles()
        .iter()
        .enumerate()
        .map(|(index, profile)| DispatchAgentPillEntry {
            id: profile.id.clone(),
            selected: selected_agent.eq_ignore_ascii_case(&profile.id),
            installed: installed_agents.contains(&profile.id),
            custom_configured: index >= BUILTIN_AGENT_IDS.len(),
        })
        .collect();
    if !selected_agent.trim().is_empty() && !entries.iter().any(|entry| entry.selected) {
        entries.push(DispatchAgentPillEntry {
            id: selected_agent.to_string(),
            selected: true,
            installed: false,
            custom_configured: true,
        });
    }
    entries
}

/// Diameter in logical pixels of section accent dots and linked-Session status indicators in the Tickets Panel (6 px balances `text_xs` headers).
const TICKET_STATUS_DOT_PX: f32 = 6.0;

/// Line height in logical pixels for unboxed inline Ticket header and runbook subtext rows (15 px keeps wrapped `text_xs` rows legible without overlapping titles).
const TICKET_SUBTEXT_LINE_HEIGHT_PX: f32 = 15.0;

/// Line height in logical pixels for multi-line Ticket card titles (16 px gives crisp vertical rhythm between `#number` headers and `Step X/Y` subtext).
const TICKET_TITLE_LINE_HEIGHT_PX: f32 = 16.0;

/// Duration in milliseconds of the smooth zoom-in transition opening Tickets zoom modals (`PROG-051`).
pub(crate) const ZOOM_MODAL_OPEN_DURATION_MS: u64 = 200;

/// Duration in milliseconds of the smooth zoom-out transition closing Tickets zoom modals (`PROG-051`).
pub(crate) const ZOOM_MODAL_CLOSE_DURATION_MS: u64 = 160;

/// Maximum logical width in pixels of the centered Tickets Kanban board modal sheet (1280 px fits 4 balanced columns comfortably).
const KANBAN_MODAL_MAX_WIDTH_PX: f32 = 1280.0;

/// Maximum logical height in pixels of the centered Tickets Kanban board modal sheet.
const KANBAN_MODAL_MAX_HEIGHT_PX: f32 = 820.0;

/// Horizontal viewport margin in logical pixels around the centered Tickets Kanban board modal sheet.
const KANBAN_MODAL_EDGE_MARGIN_X_PX: f32 = 28.0;

/// Vertical viewport margin in logical pixels around the centered Tickets Kanban board modal sheet.
const KANBAN_MODAL_EDGE_MARGIN_Y_PX: f32 = 28.0;

/// Absolute floor logical width in pixels when the viewport is narrower than margins allow.
const KANBAN_MODAL_FLOOR_WIDTH_PX: f32 = 180.0;

/// Absolute floor logical height in pixels when the viewport is shorter than margins allow.
const KANBAN_MODAL_FLOOR_HEIGHT_PX: f32 = 160.0;

/// Maximum logical width in pixels of the centered Ticket Detail modal sheet for comfortable issue reading.
const DETAIL_MODAL_MAX_WIDTH_PX: f32 = 760.0;

/// Maximum logical height in pixels of the centered Ticket Detail modal sheet.
const DETAIL_MODAL_MAX_HEIGHT_PX: f32 = 700.0;

/// Horizontal viewport margin in logical pixels around the centered Ticket Detail modal sheet.
const DETAIL_MODAL_EDGE_MARGIN_X_PX: f32 = 40.0;

/// Vertical viewport margin in logical pixels around the centered Ticket Detail modal sheet.
const DETAIL_MODAL_EDGE_MARGIN_Y_PX: f32 = 40.0;

/// Absolute floor logical width in pixels for the Ticket Detail modal on narrow viewports.
const DETAIL_MODAL_FLOOR_WIDTH_PX: f32 = 220.0;

/// Absolute floor logical height in pixels for the Ticket Detail modal on short viewports.
const DETAIL_MODAL_FLOOR_HEIGHT_PX: f32 = 180.0;

/// Initial scale ratio when zooming the Ticket Detail modal forward from an already-open Kanban board.
const DETAIL_KANBAN_ANCHOR_SCALE: f32 = 0.88;

/// Logical pixel height of runbook and sub-issue progress bars inside the Ticket Detail status bar.
const DETAIL_PROGRESS_BAR_HEIGHT_PX: f32 = 6.0;

/// Logical pixel width of the clickable runbook step-progress popover card (`PROG-051`).
const RUNBOOK_POPOVER_WIDTH_PX: f32 = 308.0;

/// Maximum logical pixel height of the clickable runbook step-progress popover before its step list scrolls internally (`PROG-051`).
const RUNBOOK_POPOVER_MAX_HEIGHT_PX: f32 = 360.0;

/// Minimum logical pixel margin keeping the runbook step-progress popover inside the viewport edges (`PROG-051`).
const RUNBOOK_POPOVER_EDGE_MARGIN_PX: f32 = 12.0;

/// Vertical offset in logical pixels placing the runbook step-progress popover cleanly beneath the clicked subtext (`PROG-051`).
const RUNBOOK_POPOVER_VERTICAL_OFFSET_PX: f32 = 14.0;

/// Maximum viewport-height ratio used to cap the zoom anchor top inset on very short windows (`PROG-051`).
const KANBAN_ANCHOR_TOP_VIEWPORT_RATIO: f32 = 0.25;

/// Maximum viewport-width ratio used to cap the fallback zoom anchor width when the Right Drawer is closed (`PROG-051`).
const KANBAN_ANCHOR_FALLBACK_WIDTH_RATIO: f32 = 0.45;

/// Fallback anchor margin in logical pixels from the right edge when opening a modal while the Right Drawer is closed.
const KANBAN_ANCHOR_FALLBACK_RIGHT_MARGIN_PX: f32 = 16.0;

/// Fallback anchor height in logical pixels when opening a modal while the Right Drawer is closed.
const KANBAN_ANCHOR_FALLBACK_HEIGHT_PX: f32 = 220.0;

/// Minimum logical width in pixels for each Kanban column so Tickets stay readable and scroll horizontally on narrow windows.
const KANBAN_COLUMN_MIN_WIDTH_PX: f32 = 248.0;

/// Logical pixel size of live Buddy sprites rendered on linked Session Tickets inside the Tickets Kanban and Detail modals.
const KANBAN_TICKET_BUDDY_SIZE_PX: f32 = 24.0;

/// Maximum backdrop scrim alpha byte (`0x80` ≈ 50% opacity black) reached when a Tickets zoom modal is fully open.
const KANBAN_BACKDROP_MAX_ALPHA_BYTE: u32 = 0x80;

/// Minimum sheet opacity applied at `progress == 0.0` during zoom animation so the zooming frame remains visible immediately.
const KANBAN_SHEET_MIN_OPACITY: f32 = 0.25;

/// Pure cubic ease-out curve `1 - (1 - t)^3` clamping out-of-range and non-finite inputs cleanly.
pub(crate) fn ease_out_cubic(t: f32) -> f32 {
    let clamped = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let inverse = 1.0 - clamped;
    1.0 - inverse * inverse * inverse
}

/// Computes normalized linear segment progress `0.0..=1.0` for an `Opening` or `Closing` transition (`RULE-027`).
fn segment_raw_t(started_at_ms: u64, span: f32, base_duration_ms: u64, now_ms: u64) -> f32 {
    if span <= 0.0 {
        return 1.0;
    }
    let effective_duration_ms = ((base_duration_ms as f32) * span).max(1.0);
    let elapsed_ms = now_ms.saturating_sub(started_at_ms) as f32;
    (elapsed_ms / effective_duration_ms).clamp(0.0, 1.0)
}

/// Clamps a stored transition `start_progress` into `0.0..=1.0`, falling back to `fallback` when non-finite.
fn sanitize_start_progress(start_progress: f32, fallback: f32) -> f32 {
    if start_progress.is_finite() {
        start_progress.clamp(0.0, 1.0)
    } else {
        fallback
    }
}

/// Pure reusable lifecycle state machine driving smooth zoom-in / zoom-out modal overlays with zero idle CPU (`#69`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) enum ZoomModalState {
    /// Modal is completely closed; native `WKWebView`s are unoccluded and zero animation frames are scheduled.
    #[default]
    Closed,
    /// Modal is actively zooming out from its anchor rect to its centered target rect.
    Opening {
        /// Monotonic millisecond timestamp when the opening segment started.
        started_at_ms: u64,
        /// Captured visual progress (`0.0..=1.0`) at transition start for seamless mid-flight reversals.
        start_progress: f32,
    },
    /// Modal is fully open at rest; native `WKWebView`s remain occluded and zero animation frames are scheduled.
    Open,
    /// Modal is actively zooming back down toward its anchor rect; native `WKWebView`s stay occluded until `Closed`.
    Closing {
        /// Monotonic millisecond timestamp when the closing segment started.
        started_at_ms: u64,
        /// Captured visual progress (`0.0..=1.0`) at transition start for seamless mid-flight reversals.
        start_progress: f32,
    },
}

impl ZoomModalState {
    /// Returns `true` across `Opening | Open | Closing` when the modal overlay is rendered and `WKWebView`s must stay occluded.
    pub(crate) const fn is_visible(&self) -> bool {
        !matches!(self, Self::Closed)
    }

    /// Returns `true` strictly while `Opening` or `Closing` so `window.request_animation_frame()` never runs at rest (`#69`).
    pub(crate) const fn is_animating(&self) -> bool {
        matches!(self, Self::Opening { .. } | Self::Closing { .. })
    }

    /// Returns `true` while the modal is `Opening` or `Open` and should accept user actions rather than dismissing.
    pub(crate) const fn is_interactive(&self) -> bool {
        matches!(self, Self::Opening { .. } | Self::Open)
    }

    /// Computes eased visual zoom progress in `0.0..=1.0` at monotonic timestamp `now_ms`.
    pub(crate) fn visual_progress(&self, now_ms: u64) -> f32 {
        match *self {
            Self::Closed => 0.0,
            Self::Open => 1.0,
            Self::Opening {
                started_at_ms,
                start_progress,
            } => {
                let start = sanitize_start_progress(start_progress, 0.0);
                let remaining = (1.0 - start).clamp(0.0, 1.0);
                let raw_t = segment_raw_t(
                    started_at_ms,
                    remaining,
                    ZOOM_MODAL_OPEN_DURATION_MS,
                    now_ms,
                );
                (start + remaining * ease_out_cubic(raw_t)).clamp(0.0, 1.0)
            }
            Self::Closing {
                started_at_ms,
                start_progress,
            } => {
                let start = sanitize_start_progress(start_progress, 1.0);
                let raw_t =
                    segment_raw_t(started_at_ms, start, ZOOM_MODAL_CLOSE_DURATION_MS, now_ms);
                (start * (1.0 - ease_out_cubic(raw_t))).clamp(0.0, 1.0)
            }
        }
    }

    /// Advances completed `Opening -> Open` and `Closing -> Closed` transitions at `now_ms`, returning `true` when state changed.
    pub(crate) fn advance(&mut self, now_ms: u64) -> bool {
        match *self {
            Self::Opening {
                started_at_ms,
                start_progress,
            } => {
                let start = sanitize_start_progress(start_progress, 0.0);
                let remaining = (1.0 - start).clamp(0.0, 1.0);
                if segment_raw_t(
                    started_at_ms,
                    remaining,
                    ZOOM_MODAL_OPEN_DURATION_MS,
                    now_ms,
                ) >= 1.0
                {
                    *self = Self::Open;
                    return true;
                }
                false
            }
            Self::Closing {
                started_at_ms,
                start_progress,
            } => {
                let start = sanitize_start_progress(start_progress, 1.0);
                if segment_raw_t(started_at_ms, start, ZOOM_MODAL_CLOSE_DURATION_MS, now_ms) >= 1.0
                {
                    *self = Self::Closed;
                    return true;
                }
                false
            }
            Self::Closed | Self::Open => false,
        }
    }

    /// Starts zooming open from `Closed`, or smoothly reverses mid-flight from `Closing` without a visual jump.
    pub(crate) fn start_open(&mut self, now_ms: u64) {
        match *self {
            Self::Open | Self::Opening { .. } => {}
            Self::Closed => {
                *self = Self::Opening {
                    started_at_ms: now_ms,
                    start_progress: 0.0,
                };
            }
            Self::Closing { .. } => {
                let current = self.visual_progress(now_ms);
                if current >= 1.0 {
                    *self = Self::Open;
                } else {
                    *self = Self::Opening {
                        started_at_ms: now_ms,
                        start_progress: current,
                    };
                }
            }
        }
    }

    /// Starts zooming closed from `Open`, or smoothly reverses mid-flight from `Opening` without a visual jump.
    pub(crate) fn start_close(&mut self, now_ms: u64) {
        match *self {
            Self::Closed | Self::Closing { .. } => {}
            Self::Open => {
                *self = Self::Closing {
                    started_at_ms: now_ms,
                    start_progress: 1.0,
                };
            }
            Self::Opening { .. } => {
                let current = self.visual_progress(now_ms);
                if current <= 0.0 {
                    *self = Self::Closed;
                } else {
                    *self = Self::Closing {
                        started_at_ms: now_ms,
                        start_progress: current,
                    };
                }
            }
        }
    }

    /// Snaps any in-flight `Opening` / `Closing` transition to its settled endpoint on window blur (`#69`), returning `true` if changed.
    pub(crate) fn snap_on_blur(&mut self) -> bool {
        match *self {
            Self::Opening { .. } => {
                *self = Self::Open;
                true
            }
            Self::Closing { .. } => {
                *self = Self::Closed;
                true
            }
            Self::Closed | Self::Open => false,
        }
    }
}

/// Lifecycle and cached-record state for the clickable Ticket Detail pop-up zoom modal.
#[derive(Debug, Clone, Default)]
pub(crate) struct TicketDetailModalState {
    /// Currently selected Ticket identifier, retained through `Closing` zoom-out.
    pub(crate) ticket_id: Option<TicketId>,
    /// Fallback snapshot used if a background sync temporarily removes the Ticket during close animation.
    pub(crate) fallback_record: Option<TicketRecord>,
    /// Shared zoom transition state machine (`#69` 0 Hz idle CPU).
    pub(crate) zoom: ZoomModalState,
}

impl TicketDetailModalState {
    /// Returns `true` while the Ticket Detail modal is rendered (`Opening | Open | Closing`) with a selected Ticket.
    pub(crate) const fn is_visible(&self) -> bool {
        self.zoom.is_visible() && self.ticket_id.is_some()
    }

    /// Returns `true` strictly while the Ticket Detail modal is actively zooming (`Opening | Closing`).
    pub(crate) const fn is_animating(&self) -> bool {
        self.zoom.is_animating()
    }

    /// Returns `true` while the Ticket Detail modal is `Opening` or `Open` and should accept user interactions.
    pub(crate) const fn is_interactive(&self) -> bool {
        self.zoom.is_interactive() && self.ticket_id.is_some()
    }

    /// Opens or switches the Ticket Detail modal to `record`, smoothly zooming forward from `now_ms`.
    pub(crate) fn open(&mut self, record: TicketRecord, now_ms: u64) {
        self.ticket_id = Some(record.id.clone());
        self.fallback_record = Some(record);
        self.zoom.start_open(now_ms);
    }

    /// Starts smoothly zooming the Ticket Detail modal closed from `now_ms`.
    pub(crate) fn close(&mut self, now_ms: u64) {
        self.zoom.start_close(now_ms);
        if !self.zoom.is_visible() {
            self.ticket_id = None;
            self.fallback_record = None;
        }
    }

    /// Immediately resets the Ticket Detail modal to `Closed` and clears its selected Ticket.
    pub(crate) fn close_immediately(&mut self) {
        self.zoom = ZoomModalState::Closed;
        self.ticket_id = None;
        self.fallback_record = None;
    }

    /// Advances the zoom animation at `now_ms`, clearing cached Ticket metadata once `Closed`.
    pub(crate) fn advance(&mut self, now_ms: u64) -> bool {
        let changed = self.zoom.advance(now_ms);
        if !self.zoom.is_visible() {
            self.ticket_id = None;
            self.fallback_record = None;
        }
        changed
    }

    /// Snaps any in-flight zoom transition on window blur (`#69`), clearing cached Ticket metadata if now `Closed`.
    pub(crate) fn snap_on_blur(&mut self) -> bool {
        let changed = self.zoom.snap_on_blur();
        if !self.zoom.is_visible() {
            self.ticket_id = None;
            self.fallback_record = None;
        }
        changed
    }

    /// Returns current eased visual progress in `0.0..=1.0` at `now_ms`.
    pub(crate) fn visual_progress(&self, now_ms: u64) -> f32 {
        self.zoom.visual_progress(now_ms)
    }

    /// Resolves the live `TicketRecord` from `records` by `ticket_id`, falling back to `fallback_record`.
    pub(crate) fn resolve_record<'a>(
        &'a self,
        records: &'a [TicketRecord],
    ) -> Option<&'a TicketRecord> {
        let ticket_id = self.ticket_id.as_ref()?;
        records
            .iter()
            .find(|candidate| &candidate.id == ticket_id)
            .or(self.fallback_record.as_ref())
    }
}

/// Logical pixel rectangle describing an animated Tickets zoom modal sheet inside the window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ZoomSheetRect {
    /// Horizontal offset from the window's left edge in logical pixels.
    pub(crate) left_px: f32,
    /// Vertical offset from the window's top edge in logical pixels.
    pub(crate) top_px: f32,
    /// Sheet width in logical pixels.
    pub(crate) width_px: f32,
    /// Sheet height in logical pixels.
    pub(crate) height_px: f32,
}

impl ZoomSheetRect {
    /// Linearly interpolates each rectangle coordinate from `anchor` (`0.0`) to `target` (`1.0`).
    pub(crate) fn lerp(anchor: Self, target: Self, progress: f32) -> Self {
        let t = if progress.is_finite() {
            progress.clamp(0.0, 1.0)
        } else {
            1.0
        };
        Self {
            left_px: anchor.left_px + (target.left_px - anchor.left_px) * t,
            top_px: anchor.top_px + (target.top_px - anchor.top_px) * t,
            width_px: anchor.width_px + (target.width_px - anchor.width_px) * t,
            height_px: anchor.height_px + (target.height_px - anchor.height_px) * t,
        }
    }
}

/// Sanitizes a viewport dimension, substituting `fallback` whenever the input is non-finite or non-positive.
fn sanitize_viewport_dimension(dimension_px: f32, fallback_px: f32) -> f32 {
    if dimension_px.is_finite() && dimension_px > 0.0 {
        dimension_px
    } else {
        fallback_px
    }
}

/// Logical pixel sizing constraints for a centered Tickets zoom modal sheet (`RULE-027`).
#[derive(Clone, Copy)]
struct CenteredModalBounds {
    edge_margin_x_px: f32,
    edge_margin_y_px: f32,
    floor_width_px: f32,
    floor_height_px: f32,
    max_width_px: f32,
    max_height_px: f32,
}

/// Computes a centered clamped modal sheet rectangle from viewport dimensions and sheet sizing bounds (`RULE-027`).
fn compute_centered_modal_rect(
    viewport_width_px: f32,
    viewport_height_px: f32,
    bounds: CenteredModalBounds,
) -> ZoomSheetRect {
    let safe_viewport_width_px =
        sanitize_viewport_dimension(viewport_width_px, theme::DEFAULT_WINDOW_WIDTH_PX);
    let safe_viewport_height_px =
        sanitize_viewport_dimension(viewport_height_px, theme::DEFAULT_WINDOW_HEIGHT_PX);

    let available_width_px = (safe_viewport_width_px - 2.0 * bounds.edge_margin_x_px).max(0.0);
    let width_px = available_width_px
        .clamp(bounds.floor_width_px, bounds.max_width_px)
        .min(safe_viewport_width_px);

    let available_height_px = (safe_viewport_height_px - 2.0 * bounds.edge_margin_y_px).max(0.0);
    let height_px = available_height_px
        .clamp(bounds.floor_height_px, bounds.max_height_px)
        .min(safe_viewport_height_px);

    let left_px = ((safe_viewport_width_px - width_px) * 0.5).max(0.0);
    let top_px = ((safe_viewport_height_px - height_px) * 0.5).max(0.0);
    ZoomSheetRect {
        left_px,
        top_px,
        width_px,
        height_px,
    }
}

/// Computes the centered full-window target rectangle for the Tickets Kanban board, clamped safely for narrow viewports.
pub(crate) fn compute_kanban_target_rect(
    viewport_width_px: f32,
    viewport_height_px: f32,
) -> ZoomSheetRect {
    compute_centered_modal_rect(
        viewport_width_px,
        viewport_height_px,
        CenteredModalBounds {
            edge_margin_x_px: KANBAN_MODAL_EDGE_MARGIN_X_PX,
            edge_margin_y_px: KANBAN_MODAL_EDGE_MARGIN_Y_PX,
            floor_width_px: KANBAN_MODAL_FLOOR_WIDTH_PX,
            floor_height_px: KANBAN_MODAL_FLOOR_HEIGHT_PX,
            max_width_px: KANBAN_MODAL_MAX_WIDTH_PX,
            max_height_px: KANBAN_MODAL_MAX_HEIGHT_PX,
        },
    )
}

/// Computes the centered target rectangle for the Ticket Detail modal sheet, clamped safely for narrow viewports.
pub(crate) fn compute_ticket_detail_target_rect(
    viewport_width_px: f32,
    viewport_height_px: f32,
) -> ZoomSheetRect {
    compute_centered_modal_rect(
        viewport_width_px,
        viewport_height_px,
        CenteredModalBounds {
            edge_margin_x_px: DETAIL_MODAL_EDGE_MARGIN_X_PX,
            edge_margin_y_px: DETAIL_MODAL_EDGE_MARGIN_Y_PX,
            floor_width_px: DETAIL_MODAL_FLOOR_WIDTH_PX,
            floor_height_px: DETAIL_MODAL_FLOOR_HEIGHT_PX,
            max_width_px: DETAIL_MODAL_MAX_WIDTH_PX,
            max_height_px: DETAIL_MODAL_MAX_HEIGHT_PX,
        },
    )
}

/// Computes the starting/ending zoom anchor rectangle aligned to the Right Drawer Tickets region (or right-edge fallback when closed).
pub(crate) fn compute_kanban_anchor_rect(
    viewport_width_px: f32,
    viewport_height_px: f32,
    right_drawer_width_px: Option<f32>,
) -> ZoomSheetRect {
    let safe_viewport_width_px =
        sanitize_viewport_dimension(viewport_width_px, theme::DEFAULT_WINDOW_WIDTH_PX);
    let safe_viewport_height_px =
        sanitize_viewport_dimension(viewport_height_px, theme::DEFAULT_WINDOW_HEIGHT_PX);
    let top_px = theme::PANEL_HEADER_HEIGHT_PX
        .min((safe_viewport_height_px * KANBAN_ANCHOR_TOP_VIEWPORT_RATIO).max(0.0));

    match right_drawer_width_px.filter(|width| width.is_finite() && *width > 0.0) {
        Some(drawer_width) => {
            let width_px = drawer_width.min(safe_viewport_width_px).max(1.0);
            let left_px = (safe_viewport_width_px - width_px).max(0.0);
            let height_px = (safe_viewport_height_px - top_px).max(1.0);
            ZoomSheetRect {
                left_px,
                top_px,
                width_px,
                height_px,
            }
        }
        None => {
            let width_px = theme::TICKETS_PANEL_WIDTH_PX
                .min((safe_viewport_width_px * KANBAN_ANCHOR_FALLBACK_WIDTH_RATIO).max(1.0));
            let left_px =
                (safe_viewport_width_px - width_px - KANBAN_ANCHOR_FALLBACK_RIGHT_MARGIN_PX)
                    .max(0.0);
            let height_px =
                KANBAN_ANCHOR_FALLBACK_HEIGHT_PX.min((safe_viewport_height_px - top_px).max(1.0));
            ZoomSheetRect {
                left_px,
                top_px,
                width_px,
                height_px,
            }
        }
    }
}

/// Computes the zoom anchor rectangle for the Ticket Detail modal (centered scaled rect over Kanban, or Right Drawer anchor otherwise).
pub(crate) fn compute_ticket_detail_anchor_rect(
    viewport_width_px: f32,
    viewport_height_px: f32,
    right_drawer_width_px: Option<f32>,
    kanban_visible: bool,
) -> ZoomSheetRect {
    if kanban_visible {
        let target = compute_ticket_detail_target_rect(viewport_width_px, viewport_height_px);
        let width_px = (target.width_px * DETAIL_KANBAN_ANCHOR_SCALE).max(1.0);
        let height_px = (target.height_px * DETAIL_KANBAN_ANCHOR_SCALE).max(1.0);
        let left_px = target.left_px + (target.width_px - width_px) * 0.5;
        let top_px = target.top_px + (target.height_px - height_px) * 0.5;
        ZoomSheetRect {
            left_px,
            top_px,
            width_px,
            height_px,
        }
    } else {
        compute_kanban_anchor_rect(viewport_width_px, viewport_height_px, right_drawer_width_px)
    }
}

/// Computes the backdrop scrim `0xRRGGBBAA` color with alpha smoothly scaled by `progress`.
pub(crate) fn kanban_backdrop_rgba(progress: f32) -> u32 {
    if !progress.is_finite() {
        return 0;
    }
    let clamped = progress.clamp(0.0, 1.0);
    ((clamped * (KANBAN_BACKDROP_MAX_ALPHA_BYTE as f32)).round() as u32)
        .min(KANBAN_BACKDROP_MAX_ALPHA_BYTE)
}

/// Viewport and anchor metrics passed into Tickets zoom modal renderers (`render_tickets_kanban_modal`, `render_ticket_detail_modal`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ZoomModalViewport {
    /// Active GPUI window viewport width in logical pixels.
    pub(crate) width_px: f32,
    /// Active GPUI window viewport height in logical pixels.
    pub(crate) height_px: f32,
    /// Current logical width in pixels of the open Right Drawer, or `None` when collapsed.
    pub(crate) right_drawer_width_px: Option<f32>,
}

/// Viewport clearance metrics passed into `render_runbook_step_popover`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RunbookPopoverViewport {
    /// Active GPUI window viewport width in logical pixels.
    pub(crate) width_px: f32,
    /// Active GPUI window viewport height in logical pixels.
    pub(crate) height_px: f32,
    /// Whether the top-middle native Ambient Sliver `WKWebView` is mounted.
    pub(crate) ambient_visible: bool,
}

/// Clamped window-relative layout bounds for the clickable runbook step-progress popover.
#[derive(Debug, Clone, Copy, PartialEq)]
struct RunbookPopoverAnchor {
    /// Horizontal offset from the window's left edge in logical pixels.
    left_px: f32,
    /// Vertical offset from the window's top edge in logical pixels.
    top_px: f32,
    /// Rendered popover width in logical pixels, shrunk on narrow viewports.
    width_px: f32,
    /// Maximum rendered height in logical pixels so long step lists scroll internally without clipping.
    max_height_px: f32,
}

/// Computes non-clipping window-relative bounds for the clickable runbook step-progress popover near `(anchor_x_px, anchor_y_px)`.
fn compute_runbook_popover_anchor(
    anchor_x_px: f32,
    anchor_y_px: f32,
    viewport: RunbookPopoverViewport,
) -> RunbookPopoverAnchor {
    let safe_w = sanitize_viewport_dimension(viewport.width_px, theme::DEFAULT_WINDOW_WIDTH_PX);
    let safe_h = sanitize_viewport_dimension(viewport.height_px, theme::DEFAULT_WINDOW_HEIGHT_PX);
    let margin = RUNBOOK_POPOVER_EDGE_MARGIN_PX;

    let available_w = (safe_w - 2.0 * margin).max(0.0);
    let (left_px, width_px) = if available_w > 0.0 {
        let width_px = RUNBOOK_POPOVER_WIDTH_PX.min(available_w);
        let max_left_px = (safe_w - width_px - margin).max(margin);
        let preferred_left = if anchor_x_px.is_finite() {
            anchor_x_px - width_px * 0.5
        } else {
            max_left_px
        };
        (preferred_left.clamp(margin, max_left_px), width_px)
    } else {
        (0.0, RUNBOOK_POPOVER_WIDTH_PX.min(safe_w).max(1.0))
    };

    let raw_top_margin = if viewport.ambient_visible {
        theme::AMBIENT_SLIVER_HEIGHT_PX + margin
    } else {
        margin
    };
    let effective_top_margin = raw_top_margin.min((safe_h - margin).max(0.0));
    let available_h = (safe_h - effective_top_margin - margin).max(0.0);
    let (top_px, max_height_px) = if available_h > 0.0 {
        let clamped_height = RUNBOOK_POPOVER_MAX_HEIGHT_PX.min(available_h);
        let max_top_px = (safe_h - clamped_height - margin).max(effective_top_margin);
        let preferred_top = if anchor_y_px.is_finite() {
            anchor_y_px + RUNBOOK_POPOVER_VERTICAL_OFFSET_PX
        } else {
            effective_top_margin
        };
        let top_px = preferred_top.clamp(effective_top_margin, max_top_px);
        (top_px, clamped_height.max(1.0))
    } else {
        (
            effective_top_margin,
            (safe_h - effective_top_margin).max(1.0),
        )
    };

    RunbookPopoverAnchor {
        left_px,
        top_px,
        width_px,
        max_height_px,
    }
}

/// Transient UI state for the clickable runbook step-progress popover anchored near the clicked subtext.
///
/// Stores the pre-projected `RunbookProgressPopoverView` so 120 Hz renders never re-parse Ticket markdown
/// bodies and background syncs that remove `runbook:*` labels prune the popover immediately.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RunbookPopoverState {
    /// Canonical Ticket identifier whose runbook step progress is open.
    pub(crate) ticket_id: TicketId,
    /// Issue number displayed in the popover header.
    pub(crate) ticket_number: u64,
    /// Pre-projected popover view model refreshed whenever `TicketsPanelState::rebuild_grouped` runs.
    pub(crate) cached_view: RunbookProgressPopoverView,
    /// Window-relative horizontal click coordinate in logical pixels.
    pub(crate) anchor_x_px: f32,
    /// Window-relative vertical click coordinate in logical pixels.
    pub(crate) anchor_y_px: f32,
}

/// Active pre-filled state of the Enter-to-go worktree Dispatch launcher.
#[derive(Debug, Clone)]
pub(crate) struct DispatchLauncherState {
    /// Target GitHub Issue being dispatched into a new worktree and Session.
    pub ticket: TicketRecord,
    /// Target Host selected in the launcher's Host selector pills.
    pub selected_host_id: HostId,
    /// Coding agent CLI command (preset or custom) selected for the spawned Session.
    pub selected_agent: String,
    /// Resolved checkout root path for `ticket.repository` on `selected_host_id`, or `None` if unconfigured.
    pub repo_root: Option<String>,
    /// Precomputed worktree/branch `DispatchPlan` preview, or the validation reason blocking launch.
    pub cached_preview: Result<DispatchPlan, String>,
    /// `true` while background worktree creation is running so duplicate Enter presses are ignored.
    pub launching: bool,
    /// Inline launch error returned by worktree creation or Session spawning.
    pub error: Option<String>,
}

impl DispatchLauncherState {
    /// Builds a launcher state with a precomputed `DispatchPlan` preview resolved via `registry`.
    pub(crate) fn new(
        ticket: TicketRecord,
        selected_host_id: HostId,
        selected_agent: String,
        repo_root: Option<String>,
        registry: &AgentRegistry,
    ) -> Self {
        let cached_preview = compute_preview(
            &ticket,
            &selected_host_id,
            &selected_agent,
            repo_root.as_deref(),
            registry,
        );
        Self {
            ticket,
            selected_host_id,
            selected_agent,
            repo_root,
            cached_preview,
            launching: false,
            error: None,
        }
    }

    /// Recomputes the cached `DispatchPlan` preview after changing Host, Agent, or repo root.
    pub(crate) fn recompute_preview(&mut self, registry: &AgentRegistry) {
        self.cached_preview = compute_preview(
            &self.ticket,
            &self.selected_host_id,
            &self.selected_agent,
            self.repo_root.as_deref(),
            registry,
        );
    }
}

/// Computes a `DispatchPlan` preview for the launcher using `registry`, returning an actionable config error if `repo_root` is missing.
fn compute_preview(
    ticket: &TicketRecord,
    host_id: &HostId,
    agent_command: &str,
    repo_root: Option<&str>,
    registry: &AgentRegistry,
) -> Result<DispatchPlan, String> {
    let Some(repo_root) = repo_root else {
        return Err(format!(
            "No checkout path known for {} on {}. Add it under [repos] in ~/.config/owo/mux.toml.",
            ticket.repository, host_id
        ));
    };
    plan_worktree_dispatch_with_registry(
        &DispatchRequest {
            ticket: ticket.clone(),
            repo_root: repo_root.to_string(),
            host_id: host_id.clone(),
            agent_command: agent_command.to_string(),
        },
        registry,
        false,
    )
    .map_err(|err| err.to_string())
}

/// Cache invalidation key guarding `TicketsPanelState::cached_kanban` so 120 Hz zoom frames avoid per-frame Ticket clones and sorts.
#[derive(Debug, Clone, PartialEq, Eq)]
struct KanbanCacheKey {
    /// Generation bumped whenever Ticket records, filter, `current_repo`, or links rebuild via `rebuild_grouped`.
    records_generation: u64,
    /// Active Tickets scope filter (`CurrentRepo` vs all watched repos).
    filter: TicketFilter,
    /// Active Session repository slug when scoped to `CurrentRepo`.
    current_repo: Option<RepoSlug>,
    /// Sorted snapshot of linked `(TicketId, SessionId, SessionStatus)` pairs so live status transitions re-route Tickets immediately.
    linked_session_states: Vec<(TicketId, SessionId, SessionStatus)>,
}

/// UI and background-sync state for the collapsible right-hand Tickets Panel.
pub(crate) struct TicketsPanelState {
    /// Ticket tracker adapter (`GhTicketSource` in production) used for background issue fetches and claims.
    pub source: Arc<dyn TicketSource>,
    /// Parsed `[tickets]`, `[dispatch]`, `[repos]`, and `[agents.*]` configuration from `~/.config/owo/mux.toml`.
    pub config: TicketsConfig,
    /// Agent profile IDs detected as installed on the local machine's `PATH` (for launcher highlighting and default fallback).
    pub installed_agents: HashSet<String>,
    /// Local filesystem checkout roots discovered from local Sessions, keyed by `RepoSlug`.
    pub local_discovered_repo_paths: BTreeMap<RepoSlug, String>,
    /// Repositories discovered across local Sessions, remote Hosts, or `[repos]` matching.
    pub discovered_repos: BTreeSet<RepoSlug>,
    /// Cache mapping `(host_id, normalized_working_dir)` to discovered `RepoSlug` (or `None`).
    pub dir_repo_cache: HashMap<(HostId, String), Option<RepoSlug>>,
    /// Repositories whose open Tickets have been successfully fetched at least once.
    pub fetched_repos: HashSet<RepoSlug>,
    /// Repositories with an active background `TicketSource::list_open` request.
    pub in_flight_repo_fetches: HashSet<RepoSlug>,
    /// Repositories currently covered by an in-flight `refresh_tickets` sweep.
    pub refreshing_repos: HashSet<RepoSlug>,
    /// Monotonic fetch generation per repo so slower background fetches never clobber newer records.
    pub repo_fetch_generations: HashMap<RepoSlug, u64>,
    /// Wrapping monotonic counter backing `repo_fetch_generations`.
    pub next_fetch_generation: u64,
    /// `(host_id, normalized_working_dir)` keys with an active background git/SSH probe.
    pub in_flight_dir_lookups: HashSet<(HostId, String)>,
    /// Resolved repository for the currently active Session, used when `filter` is `CurrentRepo`.
    pub current_repo: Option<RepoSlug>,
    /// Active Tickets Panel scope filter (`CurrentRepo`, `AllWatchedRepos`, `Frontier`, `Active`, or `Blocked`).
    pub filter: TicketFilter,
    /// Latest merged open Ticket records fetched across watched and discovered repositories.
    pub records: Vec<TicketRecord>,
    /// Cached grouped view rebuilt only when tickets, filter, `current_repo`, or Session links change.
    pub cached_grouped: GroupedTickets,
    /// Cached parsed `RunbookStepProgress` per Ticket id rebuilt alongside `cached_grouped` so 120 Hz renders never re-scan markdown bodies.
    cached_runbook_steps: HashMap<TicketId, RunbookStepProgress>,
    /// Wrapping monotonic generation bumped on `rebuild_grouped` to invalidate `cached_kanban`.
    records_generation: u64,
    /// Cached 4-column Kanban projection reused across 120 Hz zoom frames and background PTY repaints.
    cached_kanban: KanbanBoardColumns,
    /// Cache invalidation key corresponding to `cached_kanban`.
    cached_kanban_key: Option<KanbanCacheKey>,
    /// `true` while a full `refresh_tickets` background sweep is executing.
    pub refresh_in_flight: bool,
    /// Current lifecycle phase of repo discovery and Ticket fetching for the status bar and `TicketsStateSnapshot`.
    pub sync_phase: TicketSyncPhase,
    /// Monotonic millisecond timestamp of the most recent completed Ticket sync across any repository.
    pub last_synced_at_ms: Option<u64>,
    /// Per-repository monotonic millisecond timestamp of the most recent successful `list_open` fetch.
    pub repo_last_synced_ms: HashMap<RepoSlug, u64>,
    /// Wrapping monotonic sweep generation incremented on every `refresh_tickets` call so superseded sweeps abort cleanly.
    pub refresh_sweep_generation: u64,
    /// Last rendered 4 Hz spinner frame step while syncing, preventing redundant repaints between frames.
    last_status_spinner_step: Option<u64>,
    /// Last rendered coarse relative-age bucket when idle, preventing redundant repaints between bucket boundaries.
    last_status_age_bucket: Option<RelativeSyncAgeBucket>,
    /// Derived loading indicator shown on the Sync button during refresh, auto-fetch, or active-Session lookup.
    pub loading: bool,
    /// Persistent error from parsing `~/.config/owo/mux.toml` (never wiped by refresh).
    pub config_error: Option<String>,
    /// Transient error from `gh` sync or claim operations.
    pub status_error: Option<String>,
    /// Transient inline notice from coordinated active-session Dispatch (for example when no Session is open).
    pub dispatch_notice: Option<String>,
    /// Open Enter-to-go Dispatch confirmation launcher, opened via Command Palette or MCP/CLI.
    pub dispatch_launcher: Option<DispatchLauncherState>,
    /// Open clickable runbook step-progress popover, present only while a `runbook:*` subtext entry is toggled open.
    pub runbook_popover: Option<RunbookPopoverState>,
    /// Wrapping generation counter incremented on launch/cancel so cancelled worktree tasks are ignored on completion.
    pub dispatch_generation: u64,
    /// Owned GPUI task handle for the latest `refresh_tickets` run (replaced on manual re-sync).
    pub refresh_task: Option<Task<()>>,
    /// Owned GPUI task handle for the active worktree creation task (dropped on cancel).
    pub dispatch_task: Option<Task<()>>,
}

impl TicketsPanelState {
    /// Initializes panel state from parsed `config.toml` without running synchronous `git` calls on startup.
    pub(crate) fn new(config: TicketsConfig, config_error: Option<String>) -> Self {
        Self {
            source: Arc::new(GhTicketSource::new()),
            config,
            installed_agents: HashSet::new(),
            local_discovered_repo_paths: BTreeMap::new(),
            discovered_repos: BTreeSet::new(),
            dir_repo_cache: HashMap::new(),
            fetched_repos: HashSet::new(),
            in_flight_repo_fetches: HashSet::new(),
            refreshing_repos: HashSet::new(),
            repo_fetch_generations: HashMap::new(),
            next_fetch_generation: 0,
            in_flight_dir_lookups: HashSet::new(),
            current_repo: None,
            filter: TicketFilter::CurrentRepo,
            records: Vec::new(),
            cached_grouped: GroupedTickets::default(),
            cached_runbook_steps: HashMap::new(),
            records_generation: 0,
            cached_kanban: KanbanBoardColumns::default(),
            cached_kanban_key: None,
            refresh_in_flight: false,
            sync_phase: TicketSyncPhase::Idle,
            last_synced_at_ms: None,
            repo_last_synced_ms: HashMap::new(),
            refresh_sweep_generation: 0,
            last_status_spinner_step: None,
            last_status_age_bucket: None,
            loading: false,
            config_error,
            status_error: None,
            dispatch_notice: None,
            dispatch_launcher: None,
            runbook_popover: None,
            dispatch_generation: 0,
            refresh_task: None,
            dispatch_task: None,
        }
    }

    /// Allocates and records the next fetch generation for `repo` so older responses are ignored.
    pub(crate) fn bump_repo_fetch_generation(&mut self, repo: &RepoSlug) -> u64 {
        self.next_fetch_generation = self.next_fetch_generation.wrapping_add(1);
        let generation = self.next_fetch_generation;
        self.repo_fetch_generations.insert(repo.clone(), generation);
        generation
    }

    /// Recomputes `loading` and non-sweep `sync_phase` from full refresh, per-repo auto-fetch, and active-session lookup state.
    pub(crate) fn update_loading_flag(&mut self, active_lookup_key: Option<&(HostId, String)>) {
        let active_lookup_in_flight =
            active_lookup_key.is_some_and(|key| self.in_flight_dir_lookups.contains(key));
        let discovering_current_repo = self.filter == TicketFilter::CurrentRepo
            && self.current_repo.is_none()
            && active_lookup_in_flight;
        self.loading = self.refresh_in_flight
            || !self.in_flight_repo_fetches.is_empty()
            || discovering_current_repo;
        if !self.refresh_in_flight {
            self.sync_phase = if let Some(repo) = self.in_flight_repo_fetches.iter().next().cloned()
            {
                TicketSyncPhase::SyncingRepo { repo }
            } else if discovering_current_repo {
                TicketSyncPhase::DiscoveringRepos { target_count: 1 }
            } else {
                TicketSyncPhase::Idle
            };
        }
    }

    /// Returns `true` when at least one configured or discovered repository is watched without heap allocations.
    pub(crate) fn has_watched_repos(&self) -> bool {
        !self.config.watched_repos.is_empty()
            || !self.local_discovered_repo_paths.is_empty()
            || !self.discovered_repos.is_empty()
            || self.current_repo.is_some()
    }

    /// Returns `true` while any discovery, sweep, or single-repo Ticket fetch is active.
    pub(crate) fn is_syncing(&self) -> bool {
        self.sync_phase.is_syncing() || self.loading
    }

    /// Returns the active UI filter directly without falling back from `CurrentRepo` to `AllWatchedRepos` when `current_repo` is `None`.
    pub(crate) const fn effective_filter(&self) -> TicketFilter {
        self.filter
    }

    /// Records a successful fetch for `repo` at monotonic timestamp `now_ms`, updating per-repo and aggregate freshness.
    pub(crate) fn record_repo_synced(&mut self, repo: &RepoSlug, now_ms: u64) {
        self.fetched_repos.insert(repo.clone());
        self.repo_last_synced_ms.insert(repo.clone(), now_ms);
        self.last_synced_at_ms = Some(now_ms);
        if self.effective_filter() != TicketFilter::CurrentRepo
            || self.current_repo.as_ref() == Some(repo)
        {
            self.last_status_age_bucket = Some(RelativeSyncAgeBucket::JustNow);
        }
    }

    /// Returns the effective last-synced monotonic timestamp for the active scope (`CurrentRepo` returns `None` when no repository is linked).
    pub(crate) fn effective_last_synced_at_ms(&self) -> Option<u64> {
        if self.filter == TicketFilter::CurrentRepo {
            return self
                .current_repo
                .as_ref()
                .and_then(|repo| self.repo_last_synced_ms.get(repo).copied());
        }
        self.last_synced_at_ms
    }

    /// Returns `true` only when the visible Tickets status bar needs a repaint for a 4 Hz spinner frame or coarse age boundary.
    pub(crate) fn poll_status_bar_changed_if_visible(
        &mut self,
        window_is_active: bool,
        tickets_visible: bool,
        now_ms: u64,
    ) -> bool {
        if !window_is_active || !tickets_visible {
            return false;
        }
        if self.sync_phase.is_syncing() {
            self.last_status_age_bucket = None;
            let step = now_ms / TICKET_SPINNER_FRAME_DURATION_MS;
            if self.last_status_spinner_step != Some(step) {
                self.last_status_spinner_step = Some(step);
                return true;
            }
            return false;
        }
        self.last_status_spinner_step = None;
        if self.status_error.is_some() {
            self.last_status_age_bucket = None;
            return false;
        }
        let Some(synced_at_ms) = self.effective_last_synced_at_ms() else {
            self.last_status_age_bucket = None;
            return false;
        };
        let bucket = relative_sync_age_bucket(synced_at_ms, now_ms);
        if self.last_status_age_bucket != Some(bucket) {
            self.last_status_age_bucket = Some(bucket);
            true
        } else {
            false
        }
    }

    /// Returns whether the Enter-to-go Dispatch launcher is currently open.
    pub(crate) fn has_open_dispatch_launcher(&self) -> bool {
        self.dispatch_launcher.is_some()
    }

    /// Opens (idempotently) the runbook step-progress popover for `record` near `(anchor_x_px, anchor_y_px)`.
    ///
    /// Strictly refuses to open for Tickets without a valid `runbook:*` label and returns `true` when opened.
    pub(crate) fn open_runbook_popover(
        &mut self,
        record: &TicketRecord,
        anchor_x_px: f32,
        anchor_y_px: f32,
    ) -> bool {
        let Some(cached_view) = project_runbook_progress_popover(record) else {
            self.runbook_popover = None;
            return false;
        };
        self.runbook_popover = Some(RunbookPopoverState {
            ticket_id: record.id.clone(),
            ticket_number: record.number,
            cached_view,
            anchor_x_px,
            anchor_y_px,
        });
        true
    }

    /// Toggles the runbook step-progress popover for `record` near `(anchor_x_px, anchor_y_px)`.
    ///
    /// Strictly refuses to open for Tickets without a valid `runbook:*` label, toggles closed when
    /// clicked again for the same Ticket, and returns `true` when the popover is open afterward.
    pub(crate) fn toggle_runbook_popover(
        &mut self,
        record: &TicketRecord,
        anchor_x_px: f32,
        anchor_y_px: f32,
    ) -> bool {
        if self
            .runbook_popover
            .as_ref()
            .is_some_and(|popover| popover.ticket_id == record.id)
        {
            self.runbook_popover = None;
            return false;
        }
        self.open_runbook_popover(record, anchor_x_px, anchor_y_px)
    }

    /// Refreshes the open runbook popover against updated `self.records`, pruning it immediately if a sync removed its `runbook:*` label.
    fn sync_runbook_popover_with_records(&mut self) {
        let Some(popover) = self.runbook_popover.as_mut() else {
            return;
        };
        if let Some(live_record) = self
            .records
            .iter()
            .find(|candidate| candidate.id == popover.ticket_id)
        {
            match project_runbook_progress_popover(live_record) {
                Some(updated_view) => {
                    popover.ticket_number = live_record.number;
                    popover.cached_view = updated_view;
                }
                None => {
                    self.runbook_popover = None;
                }
            }
        }
    }

    /// Dismisses any open runbook step-progress popover, returning `true` if one was open.
    pub(crate) fn dismiss_runbook_popover(&mut self) -> bool {
        self.runbook_popover.take().is_some()
    }

    /// Returns `true` while a runbook step-progress popover is open.
    pub(crate) fn has_open_runbook_popover(&self) -> bool {
        self.runbook_popover.is_some()
    }

    /// Returns the Ticket id whose runbook step-progress popover is currently open, if any.
    pub(crate) fn active_runbook_popover_ticket_id(&self) -> Option<&TicketId> {
        self.runbook_popover
            .as_ref()
            .map(|popover| &popover.ticket_id)
    }

    /// Returns deduplicated watched repos from `config.toml` plus discovered local/remote Session repos.
    pub(crate) fn watched_repos(&self) -> Vec<RepoSlug> {
        let mut discovered: Vec<RepoSlug> = self
            .local_discovered_repo_paths
            .keys()
            .chain(self.discovered_repos.iter())
            .cloned()
            .collect();
        if let Some(current) = &self.current_repo {
            discovered.push(current.clone());
        }
        merge_watched_repos(&self.config.watched_repos, &discovered)
    }

    /// Resolves the checkout root path for `repo` on `host_kind`.
    ///
    /// Local Hosts prefer locally discovered checkout paths (falling back to `[repos]` config).
    /// Remote SSH Hosts strictly require `[repos]` config so local paths are never sent over SSH.
    pub(crate) fn resolve_repo_root_for_host(
        &self,
        repo: &RepoSlug,
        host_kind: Option<&HostKind>,
    ) -> Option<String> {
        match host_kind {
            Some(HostKind::Local) => self
                .local_discovered_repo_paths
                .get(repo)
                .or_else(|| self.config.repo_paths.get(repo))
                .cloned(),
            Some(HostKind::RemoteSsh { .. }) | None => self.config.repo_paths.get(repo).cloned(),
        }
    }

    /// Rebuilds the cached Frontier / Active / Blocked sections, per-Ticket runbook step cache,
    /// and live runbook popover state so 120 Hz renders stay allocation-free.
    pub(crate) fn rebuild_grouped(&mut self, controller: &CockpitController) {
        let linked = controller.linked_sessions_by_ticket();
        let effective_filter = self.effective_filter();
        self.cached_grouped = group_tickets(
            &self.records,
            &linked,
            effective_filter,
            self.current_repo.as_ref(),
        );
        self.cached_runbook_steps.clear();
        for record in &self.records {
            if let Some(progress) = record.runbook_step_progress() {
                self.cached_runbook_steps
                    .insert(record.id.clone(), progress);
            }
        }
        self.sync_runbook_popover_with_records();
        self.records_generation = self.records_generation.wrapping_add(1);
    }

    /// Returns the cached 4-column Kanban projection alongside a read-only borrow of the runbook step cache
    /// so callers avoid cloning while holding the projection borrow.
    fn kanban_columns_with_runbook_state(
        &mut self,
        controller: &CockpitController,
    ) -> (&KanbanBoardColumns, &HashMap<TicketId, RunbookStepProgress>) {
        let _ = self.kanban_columns(controller);
        (&self.cached_kanban, &self.cached_runbook_steps)
    }

    /// Returns the cached 4-column Kanban projection, rebuilding only when Tickets, scope, links, or a linked Session's live status changed.
    pub(crate) fn kanban_columns(&mut self, controller: &CockpitController) -> &KanbanBoardColumns {
        let linked_sessions = controller.linked_sessions_by_ticket();
        let effective_filter = self.effective_filter();
        let mut linked_session_states: Vec<(TicketId, SessionId, SessionStatus)> = linked_sessions
            .iter()
            .filter_map(|(ticket_id, &session_id)| {
                controller
                    .session(session_id)
                    .map(|session| (ticket_id.clone(), session_id, session.status))
            })
            .collect();
        linked_session_states.sort_by(|left, right| {
            left.0
                .as_str()
                .cmp(right.0.as_str())
                .then_with(|| left.1.cmp(&right.1))
        });

        let key = KanbanCacheKey {
            records_generation: self.records_generation,
            filter: effective_filter,
            current_repo: self.current_repo.clone(),
            linked_session_states,
        };
        if self.cached_kanban_key.as_ref() != Some(&key) {
            let session_statuses: HashMap<SessionId, SessionStatus> = key
                .linked_session_states
                .iter()
                .map(|(_, session_id, status)| (*session_id, *status))
                .collect();
            self.cached_kanban = project_kanban_columns(
                &self.records,
                &linked_sessions,
                &session_statuses,
                effective_filter,
                self.current_repo.as_ref(),
            );
            self.cached_kanban_key = Some(key);
        }
        &self.cached_kanban
    }

    /// Resolves the effective default dispatch agent: configured `[dispatch].default_agent`,
    /// else first installed built-in coding agent on `PATH`, else `"zsh"` (`RULE-027`).
    pub(crate) fn resolved_default_agent(&self) -> String {
        let installed_refs: Vec<&str> = self.installed_agents.iter().map(String::as_str).collect();
        resolve_default_agent(self.config.configured_default_agent(), &installed_refs)
    }

    /// Opens the pre-filled Dispatch launcher for `ticket` using `mux.toml` and installed-agent defaults,
    /// falling back to the first registered Host when `default_host` is not configured under `[hosts]`.
    pub(crate) fn open_dispatch_launcher(
        &mut self,
        ticket: TicketRecord,
        controller: &CockpitController,
    ) {
        let selected_host = controller
            .hosts()
            .iter()
            .find(|host| host.id == self.config.default_host)
            .or_else(|| controller.hosts().first());
        let selected_host_id =
            selected_host.map_or_else(|| self.config.default_host.clone(), |host| host.id.clone());
        let host_kind = selected_host.map(|host| &host.kind);
        let repo_root = self.resolve_repo_root_for_host(&ticket.repository, host_kind);
        let default_agent = self.resolved_default_agent();
        self.dispatch_launcher = Some(DispatchLauncherState::new(
            ticket,
            selected_host_id,
            default_agent,
            repo_root,
            &self.config.agents,
        ));
    }

    /// Advances the dispatch generation counter and drops any in-flight dispatch task.
    pub(crate) fn cancel_dispatch(&mut self) {
        self.dispatch_generation = self.dispatch_generation.wrapping_add(1);
        self.dispatch_launcher = None;
        self.dispatch_task = None;
    }
}

/// Pure heading and subtext copy rendered inside the Tickets drawer empty state (`RULE-024`, `RULE-027`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct TicketsEmptyStateCopy {
    /// Optional semibold primary heading displayed above `body`.
    heading: Option<&'static str>,
    /// Concise secondary copy explaining why no Tickets are displayed.
    body: String,
}

/// Resolves the Tickets drawer empty-state copy when no Tickets are visible and no sync is in flight.
fn tickets_empty_state_copy(
    effective_filter: TicketFilter,
    current_repo: Option<&RepoSlug>,
    has_watched_repos: bool,
    grouped_total_count: usize,
    loading: bool,
) -> Option<TicketsEmptyStateCopy> {
    if loading {
        return None;
    }
    if effective_filter == TicketFilter::CurrentRepo && current_repo.is_none() {
        return Some(TicketsEmptyStateCopy {
            heading: Some("No tickets"),
            body: "No repository linked to this session.".to_string(),
        });
    }
    if !has_watched_repos {
        return Some(TicketsEmptyStateCopy {
            heading: Some("No watched repositories yet"),
            body: "Open a GitHub repo Session or add watched_repos to ~/.config/owo/mux.toml."
                .to_string(),
        });
    }
    if grouped_total_count == 0 {
        let body = if effective_filter == TicketFilter::CurrentRepo
            && let Some(repo) = current_repo
        {
            format!("Clean slate — no open GitHub Issues in {}.", repo.name())
        } else {
            "Clean slate — no open GitHub Issues.".to_string()
        };
        return Some(TicketsEmptyStateCopy {
            heading: None,
            body,
        });
    }
    None
}

/// Projects the pinned Tickets footer status bar, suppressing stale other-repo sync status when scoped to `CurrentRepo` without a linked repository.
fn project_panel_tickets_status_bar(
    state: &TicketsPanelState,
    watched_repo_count: usize,
    now_ms: u64,
) -> TicketsStatusBarView {
    let filter = state.effective_filter();
    if !state.sync_phase.is_syncing()
        && state.status_error.is_none()
        && filter == TicketFilter::CurrentRepo
        && state.current_repo.is_none()
    {
        return TicketsStatusBarView {
            tone: TicketsStatusTone::Idle,
            spinner_glyph: None,
            label: "No repo linked".to_string(),
            show_retry: false,
        };
    }
    project_tickets_status_bar(&TicketsStatusBarInput {
        phase: &state.sync_phase,
        last_synced_at_ms: state.effective_last_synced_at_ms(),
        now_ms,
        status_error: state.status_error.as_deref(),
        filter,
        current_repo: state.current_repo.as_ref(),
        watched_repo_count,
    })
}

/// Resolves the concise header title for the Tickets drawer (`<repo-name>` when scoped to an active repo, else `"Tickets"`).
pub(crate) fn tickets_header_title(
    effective_filter: TicketFilter,
    current_repo: Option<&RepoSlug>,
) -> String {
    if effective_filter == TicketFilter::CurrentRepo
        && let Some(repo) = current_repo
    {
        repo.name().to_string()
    } else {
        "Tickets".to_string()
    }
}

/// Renders the Tickets tab body (repo title, right-aligned `Board` + `↻ Sync`, scrollable Frontier / Active / Blocked sections,
/// and compact pinned live sync status footer) inside the unified right-hand drawer.
pub(crate) fn render_tickets_tab_content(
    controller: &CockpitController,
    state: &TicketsPanelState,
    now_ms: u64,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let grouped = &state.cached_grouped;
    let watched_repos = state.watched_repos();
    let effective_filter = state.effective_filter();
    let show_repo_badge = effective_filter != TicketFilter::CurrentRepo && watched_repos.len() > 1;
    let header_title = tickets_header_title(effective_filter, state.current_repo.as_ref());

    let mut content = div()
        .id("tickets-panel-scroll")
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
        .p_2p5()
        .flex()
        .flex_col()
        .gap_3();

    if let Some(launcher) = &state.dispatch_launcher {
        content = content.child(render_dispatch_launcher(
            controller,
            launcher,
            &state.config.agents,
            &state.installed_agents,
            "drawer",
            colors,
            cx,
        ));
    }

    if let Some(config_err) = &state.config_error {
        content = content.child(render_error_banner(config_err, colors));
    }

    if let Some(status_err) = &state.status_error {
        content = content.child(render_error_banner(status_err, colors));
    }

    if let Some(empty_state) = tickets_empty_state_copy(
        effective_filter,
        state.current_repo.as_ref(),
        !watched_repos.is_empty(),
        grouped.total_count(),
        state.loading,
    ) {
        let mut empty_card = div()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .p_3()
            .rounded_md()
            .bg(rgb(colors.bg_surface))
            .border_1()
            .border_color(rgb(colors.border_subtle))
            .flex()
            .flex_col()
            .gap_1();
        if let Some(heading) = empty_state.heading {
            empty_card = empty_card.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(colors.text_primary))
                    .child(heading),
            );
        }
        content = content.child(
            empty_card.child(
                div()
                    .text_xs()
                    .text_color(rgb(colors.text_secondary))
                    .child(empty_state.body),
            ),
        );
    } else {
        content = content
            .child(render_section(
                SectionDisplay {
                    title: "FRONTIER",
                    accent_color: colors.status_running,
                    show_repo_badge,
                    kind: SectionKind::Frontier,
                    cached_runbook_steps: &state.cached_runbook_steps,
                    colors,
                },
                &grouped.frontier,
                controller,
                cx,
            ))
            .child(render_section(
                SectionDisplay {
                    title: "ACTIVE",
                    accent_color: colors.border_accent,
                    show_repo_badge,
                    kind: SectionKind::Active,
                    cached_runbook_steps: &state.cached_runbook_steps,
                    colors,
                },
                &grouped.active,
                controller,
                cx,
            ))
            .child(render_section(
                SectionDisplay {
                    title: "BLOCKED",
                    accent_color: colors.status_attention,
                    show_repo_badge,
                    kind: SectionKind::Blocked,
                    cached_runbook_steps: &state.cached_runbook_steps,
                    colors,
                },
                &grouped.blocked,
                controller,
                cx,
            ));
    }

    div()
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .px_2p5()
                .py_2()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .child(
                    div()
                        .id("tickets-header-repo-title")
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child(header_title),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .id("tickets-kanban-expand-button")
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .bg(rgb(colors.bg_surface))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .hover(|style| {
                                    style
                                        .bg(rgb(colors.bg_surface_hover))
                                        .border_color(rgb(colors.border_accent))
                                })
                                .tooltip(simple_tooltip_builder(
                                    "Open Tickets Kanban Board (⌘M)",
                                    colors,
                                ))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text_primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, window, cx| {
                                        cx.stop_propagation();
                                        shell.open_tickets_kanban(window, cx);
                                    }),
                                )
                                .child("Board"),
                        )
                        .child(
                            div()
                                .id("tickets-refresh-button")
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .bg(rgb(colors.bg_surface))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                .tooltip(simple_tooltip_builder("Refresh Tickets (⌘R)", colors))
                                .text_xs()
                                .text_color(rgb(colors.text_primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        cx.stop_propagation();
                                        shell.refresh_tickets(cx);
                                    }),
                                )
                                .child(if state.loading { "Sync…" } else { "↻ Sync" }),
                        ),
                ),
        )
        .when_some(state.dispatch_notice.as_ref(), |panel, notice| {
            panel.child(
                div()
                    .flex_shrink_0()
                    .px_2p5()
                    .pt_2()
                    .child(render_dispatch_notice_banner(notice, "drawer", colors, cx)),
            )
        })
        .child(content)
        .child(render_tickets_status_bar(
            state,
            watched_repos.len(),
            now_ms,
            colors,
            cx,
        ))
}

/// Builds the shared live sync indicator + truncated status label and optional clickable `Retry` button (`RULE-027`).
fn render_tickets_sync_status_parts(
    state: &TicketsPanelState,
    watched_repo_count: usize,
    now_ms: u64,
    retry_button_id: &'static str,
    retry_bg_color: u32,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> (gpui::AnyElement, Option<gpui::AnyElement>) {
    let status = project_panel_tickets_status_bar(state, watched_repo_count, now_ms);

    let dot_color = match status.tone {
        TicketsStatusTone::Syncing => colors.border_accent,
        TicketsStatusTone::Healthy => colors.status_running,
        TicketsStatusTone::Idle => colors.status_stopped,
        TicketsStatusTone::Error(_) => colors.status_error,
    };
    let text_color = match status.tone {
        TicketsStatusTone::Error(_) => colors.status_error,
        TicketsStatusTone::Syncing => colors.text_secondary,
        TicketsStatusTone::Healthy | TicketsStatusTone::Idle => colors.text_muted,
    };

    let indicator = if let Some(spinner) = status.spinner_glyph {
        div()
            .flex_shrink_0()
            .text_xs()
            .text_color(rgb(colors.border_accent))
            .child(spinner)
            .into_any_element()
    } else {
        div()
            .flex_shrink_0()
            .size(px(TICKET_STATUS_DOT_PX))
            .rounded_full()
            .bg(rgb(dot_color))
            .into_any_element()
    };

    let status_content = div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap_1p5()
        .child(indicator)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(rgb(text_color))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(status.label),
        )
        .into_any_element();

    let retry_button = status.show_retry.then(|| {
        div()
            .id(retry_button_id)
            .flex_shrink_0()
            .px_1p5()
            .py_0p5()
            .rounded_sm()
            .cursor_pointer()
            .bg(rgb(retry_bg_color))
            .border_1()
            .border_color(rgb(colors.status_error))
            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(colors.status_error))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, _window, cx| {
                    cx.stop_propagation();
                    shell.refresh_tickets(cx);
                }),
            )
            .child("Retry")
            .into_any_element()
    });

    (status_content, retry_button)
}

/// Renders the compact pinned bottom footer showing live sync phase/spinner, coarse relative age + scope, or classified error + `Retry`.
fn render_tickets_status_bar(
    state: &TicketsPanelState,
    watched_repo_count: usize,
    now_ms: u64,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let (status_content, retry_button) = render_tickets_sync_status_parts(
        state,
        watched_repo_count,
        now_ms,
        "tickets-status-retry-button",
        colors.bg_surface,
        colors,
        cx,
    );

    div()
        .id("tickets-status-bar")
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .px_2p5()
        .py_1p5()
        .border_t_1()
        .border_color(rgb(colors.border_subtle))
        .bg(rgb(colors.bg_panel))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(status_content)
        .when_some(retry_button, |container, button| container.child(button))
}

/// Renders a bordered error banner inside the Tickets Panel for config or `gh` sync errors.
fn render_error_banner(message: &str, colors: ThemeColors) -> impl IntoElement {
    div()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .p_2()
        .rounded_md()
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(rgb(colors.status_error))
        .text_xs()
        .text_color(rgb(colors.status_error))
        .child(message.to_string())
}

/// Renders a dismissible inline status banner for coordinated active-session Dispatch notices (`RULE-027`).
fn render_dispatch_notice_banner(
    message: &str,
    id_prefix: &'static str,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    div()
        .id(SharedString::from(format!(
            "{id_prefix}-tickets-dispatch-notice"
        )))
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .p_2()
        .rounded_md()
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(rgb(colors.status_attention))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(rgb(colors.status_attention))
                .child(message.to_string()),
        )
        .child(
            div()
                .id(SharedString::from(format!(
                    "{id_prefix}-tickets-dispatch-notice-dismiss"
                )))
                .flex_shrink_0()
                .px_1()
                .rounded_sm()
                .cursor_pointer()
                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, _window, cx| {
                        cx.stop_propagation();
                        shell.dismiss_ticket_dispatch_notice(cx);
                    }),
                )
                .child("×"),
        )
}

/// Ticket grouping bucket rendered in the Tickets Panel, controlling border styling and section-specific badges.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SectionKind {
    /// Unblocked, unassigned Tickets ready for pickup.
    Frontier,
    /// Tickets linked to a live Session with a `Focus` action.
    Active,
    /// Tickets waiting on open blockers.
    Blocked,
}

/// Ticket UI surface hosting row, tile, or modal footer action buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TicketUiSurface {
    /// Ticket row inside the collapsible Right Drawer Tickets tab.
    DrawerRow,
    /// Ticket tile inside the 4-column Tickets Kanban board modal.
    KanbanTile,
    /// Footer bar of the Ticket Detail zoom modal.
    DetailModalFooter,
}

/// Zero-allocation Ticket action button flags resolved for a Ticket UI surface (`RULE-027`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TicketSurfaceActions {
    /// Whether the surface renders a `GitHub ↗` button for the Ticket's validated external URL.
    show_github: bool,
    /// Whether the surface renders a `Focus` button for the Ticket's linked live Session.
    show_focus: bool,
}

impl TicketSurfaceActions {
    /// Returns `true` when at least one Ticket action button is shown on the surface.
    const fn has_any(self) -> bool {
        self.show_github || self.show_focus
    }
}

/// Resolves the Ticket action buttons rendered for `surface` without per-frame heap allocations (`RULE-027`).
const fn resolve_ticket_surface_actions(
    surface: TicketUiSurface,
    has_linked_session: bool,
    has_safe_url: bool,
) -> TicketSurfaceActions {
    match surface {
        TicketUiSurface::DrawerRow => TicketSurfaceActions {
            show_github: false,
            show_focus: has_linked_session,
        },
        TicketUiSurface::KanbanTile | TicketUiSurface::DetailModalFooter => TicketSurfaceActions {
            show_github: has_safe_url,
            show_focus: has_linked_session,
        },
    }
}

/// Visual configuration passed into `render_section` for one Tickets Panel bucket.
struct SectionDisplay<'a> {
    /// Section heading text displayed above the ticket rows.
    title: &'a str,
    /// RGB hex accent color for the leading section dot.
    accent_color: u32,
    /// Whether each row should display its `owner/repo` badge (enabled in `AllWatchedRepos` mode).
    show_repo_badge: bool,
    /// Grouping bucket controlling row border accent and section-specific badges.
    kind: SectionKind,
    /// Pre-parsed `RunbookStepProgress` cache keyed by `TicketId`.
    cached_runbook_steps: &'a HashMap<TicketId, RunbookStepProgress>,
    /// Active theme palette for borders, surfaces, and text.
    colors: ThemeColors,
}

/// Visual tone for one unboxed inline subtext segment on Ticket Drawer rows and Kanban cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TicketSubtextTone {
    /// Highlighted accent color for runbook step and deploy subtext (`Step 3/13 · Implement`, `Deploy`).
    Accent,
    /// Healthy emerald color for `ready` status subtext.
    Ready,
    /// Attention amber color for human-triage and blocker subtext (`ready-for-human`, `2 blocked`).
    Attention,
    /// Secondary neutral color for sub-issue counters.
    Secondary,
    /// Muted neutral color for issue numbers, repository names, and parent references.
    Muted,
}

/// One inline dot-separated metadata segment rendered as clean unboxed subtext on Ticket rows and Kanban cards (`RULE-027`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct TicketSubtextSegment {
    /// Compact display copy for this segment.
    text: String,
    /// Theme foreground tone applied without borders or pill backgrounds.
    tone: TicketSubtextTone,
    /// Applies medium/semibold weight when emphasizing issue numbers or active runbook steps.
    emphasized: bool,
}

/// Action routed when clicking a Ticket Drawer row, Kanban card, or its inline runbook/deploy subtext.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TicketCardClickTarget {
    /// Opens the Ticket Detail zoom modal showing full runbook steps, status, blockers, labels, and description.
    OpenDetailModal,
}

/// Resolves the click routing target for Ticket cards and their inline subtext across surfaces (`RULE-024`).
const fn ticket_card_click_target(surface: TicketUiSurface) -> TicketCardClickTarget {
    match surface {
        TicketUiSurface::DrawerRow
        | TicketUiSurface::KanbanTile
        | TicketUiSurface::DetailModalFooter => TicketCardClickTarget::OpenDetailModal,
    }
}

/// Formats a non-runbook GitHub deploy label (`"deploy"`, `"deploy:prod"`, `"deploy-staging"`) into concise subtext.
fn format_deploy_status_label(label: &str) -> Option<String> {
    let trimmed = label.trim();
    if trimmed.eq_ignore_ascii_case("deploy") {
        return Some("Deploy".to_string());
    }
    let prefix_len = "deploy".len();
    if trimmed.len() <= prefix_len
        || !trimmed
            .as_bytes()
            .get(..prefix_len)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"deploy"))
    {
        return None;
    }
    let remainder = &trimmed[prefix_len..];
    let suffix = remainder
        .strip_prefix(':')
        .or_else(|| remainder.strip_prefix('-'))?
        .trim();
    if suffix.is_empty() {
        None
    } else {
        Some(format!("Deploy: {suffix}"))
    }
}

/// Builds the unboxed inline header metadata segments (`#219 · repo · 2/5 sub · ↳ #200`) shared by Drawer rows and Kanban cards (`RULE-027`).
fn build_ticket_header_meta_segments(
    record: &TicketRecord,
    show_repo_badge: bool,
) -> Vec<TicketSubtextSegment> {
    let mut segments = Vec::with_capacity(4);
    segments.push(TicketSubtextSegment {
        text: format!("#{}", record.number),
        tone: TicketSubtextTone::Muted,
        emphasized: true,
    });
    if show_repo_badge {
        segments.push(TicketSubtextSegment {
            text: record.repository.name().to_string(),
            tone: TicketSubtextTone::Muted,
            emphasized: false,
        });
    }
    if record.sub_issue_total > 0 {
        segments.push(TicketSubtextSegment {
            text: format!(
                "{}/{} sub",
                record.sub_issue_completed, record.sub_issue_total
            ),
            tone: TicketSubtextTone::Secondary,
            emphasized: false,
        });
    }
    if let Some(parent) = record.parent_number {
        segments.push(TicketSubtextSegment {
            text: format!("↳ #{parent}"),
            tone: TicketSubtextTone::Muted,
            emphasized: false,
        });
    }
    segments
}

/// Builds the unboxed clickable subtext segments (`Step 3/13 · Implement · Deploy · ready · 2 blocked`)
/// shared by Drawer rows and Kanban cards without capsule pills or boxed chips (`RULE-024`, `RULE-027`).
fn build_ticket_subtext_segments(
    record: &TicketRecord,
    runbook_step: Option<&RunbookStepProgress>,
    is_ready_for_agent: bool,
    triage_label: Option<&'static str>,
    blocked_count: u32,
) -> Vec<TicketSubtextSegment> {
    let mut segments = Vec::new();
    let runbook_mentions_deploy =
        runbook_step.is_some_and(|step| step.step_name.eq_ignore_ascii_case("deploy"));

    if let Some(runbook) = runbook_step {
        segments.push(TicketSubtextSegment {
            text: runbook.pill_label(),
            tone: TicketSubtextTone::Accent,
            emphasized: true,
        });
    }

    for label in &record.labels {
        if parse_runbook_step_label(label).is_some() {
            continue;
        }
        if let Some(deploy_text) = format_deploy_status_label(label) {
            if runbook_mentions_deploy && deploy_text.eq_ignore_ascii_case("deploy") {
                continue;
            }
            if !segments
                .iter()
                .any(|existing| existing.text.eq_ignore_ascii_case(&deploy_text))
            {
                segments.push(TicketSubtextSegment {
                    text: deploy_text,
                    tone: TicketSubtextTone::Accent,
                    emphasized: false,
                });
            }
        }
    }

    if is_ready_for_agent {
        segments.push(TicketSubtextSegment {
            text: "ready".to_string(),
            tone: TicketSubtextTone::Ready,
            emphasized: false,
        });
    }

    if let Some(triage) = triage_label {
        segments.push(TicketSubtextSegment {
            text: triage.to_string(),
            tone: TicketSubtextTone::Attention,
            emphasized: false,
        });
    }

    if blocked_count > 0 {
        segments.push(TicketSubtextSegment {
            text: format!("{blocked_count} blocked"),
            tone: TicketSubtextTone::Attention,
            emphasized: false,
        });
    }

    segments
}

/// Maps `TicketSubtextTone` to its themed foreground RGB color.
const fn ticket_subtext_tone_color(tone: TicketSubtextTone, colors: ThemeColors) -> u32 {
    match tone {
        TicketSubtextTone::Accent => colors.border_accent,
        TicketSubtextTone::Ready => colors.status_running,
        TicketSubtextTone::Attention => colors.status_attention,
        TicketSubtextTone::Secondary => colors.text_secondary,
        TicketSubtextTone::Muted => colors.text_muted,
    }
}

/// Renders an unboxed dot-separated (`·`) inline subtext row shared across Ticket Drawer rows and Kanban cards (`RULE-027`).
fn render_ticket_subtext_row(segments: &[TicketSubtextSegment], colors: ThemeColors) -> Div {
    let mut row = div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .flex_wrap()
        .gap_x_1()
        .gap_y_0p5();
    for (index, segment) in segments.iter().enumerate() {
        if index > 0 {
            row = row.child(
                div()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_xs()
                    .line_height(px(TICKET_SUBTEXT_LINE_HEIGHT_PX))
                    .text_color(rgb(colors.text_muted))
                    .child("·"),
            );
        }
        let color = ticket_subtext_tone_color(segment.tone, colors);
        row = row.child(
            div()
                .flex_shrink_0()
                .max_w_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_xs()
                .line_height(px(TICKET_SUBTEXT_LINE_HEIGHT_PX))
                .when(segment.emphasized, |el| el.font_weight(FontWeight::MEDIUM))
                .text_color(rgb(color))
                .child(segment.text.clone()),
        );
    }
    row
}

/// Renders clean unboxed clickable runbook progress subtext inside the Ticket Detail status bar (`RULE-027`).
fn render_detail_runbook_subtext(
    ticket_id: &TicketId,
    runbook: &RunbookStepProgress,
    is_active: bool,
    interactive: bool,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let label = runbook.pill_label();

    div()
        .id(SharedString::from(format!(
            "detail-runbook-subtext-{}",
            ticket_id.as_str()
        )))
        .flex_1()
        .min_w_0()
        .max_w_full()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_xs()
        .font_weight(if is_active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(rgb(colors.border_accent))
        .when(interactive, |el| {
            let click_ticket_id = ticket_id.clone();
            let tooltip_copy = format!("{} — click for quick step popover", runbook.raw_label);
            el.cursor_pointer()
                .hover(|style| style.text_color(rgb(colors.text_primary)))
                .tooltip(simple_tooltip_builder(tooltip_copy, colors))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, event: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        shell.toggle_runbook_popover_by_id(
                            &click_ticket_id,
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                            window,
                            cx,
                        );
                    }),
                )
        })
        .child(label)
}

/// Appends ordered runbook checklist rows (`✓`, `● current`, `○`, `– n/a`) into `container` for both Ticket Detail and the quick step popover (`RULE-027`).
fn append_runbook_step_rows<E: ParentElement>(
    mut container: E,
    steps: &[RunbookPopoverStep],
    colors: ThemeColors,
) -> E {
    for step in steps {
        let (icon, icon_color, text_color) = match step.status {
            RunbookStepStatus::Completed => ("✓", colors.status_running, colors.text_secondary),
            RunbookStepStatus::Current => ("●", colors.border_accent, colors.text_primary),
            RunbookStepStatus::Remaining => ("○", colors.text_muted, colors.text_muted),
            RunbookStepStatus::Skipped => ("–", colors.text_muted, colors.text_muted),
        };
        let is_current = step.status == RunbookStepStatus::Current;
        let is_skipped = step.status == RunbookStepStatus::Skipped;

        container = container.child(
            div()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .px_2()
                .py_1()
                .rounded_sm()
                .when(is_current, |row| {
                    row.bg(rgb(colors.bg_surface_active))
                        .border_1()
                        .border_color(rgb(colors.border_accent))
                })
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
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(icon_color))
                                .child(icon),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .child(format!("{:02}", step.step_number)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_xs()
                                .when(is_current, |el| el.font_weight(FontWeight::SEMIBOLD))
                                .text_color(rgb(text_color))
                                .child(step.label.clone()),
                        ),
                )
                .when(is_current, |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .px_1()
                            .rounded_sm()
                            .bg(rgb(colors.bg_panel))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.border_accent))
                            .child("current"),
                    )
                })
                .when(is_skipped, |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(rgb(colors.text_muted))
                            .child("n/a"),
                    )
                }),
        );
    }
    container
}

/// Renders a titled Tickets Panel section (`Frontier`, `Active`, or `Blocked`) or a muted `None` placeholder.
fn render_section(
    display: SectionDisplay<'_>,
    tickets: &[GroupedTicket],
    controller: &CockpitController,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let SectionDisplay {
        title,
        accent_color,
        show_repo_badge,
        kind,
        cached_runbook_steps,
        colors,
    } = display;
    let mut section = div()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .justify_between()
                .px_0p5()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_shrink_0()
                                .size(px(TICKET_STATUS_DOT_PX))
                                .rounded_full()
                                .bg(rgb(accent_color)),
                        )
                        .child(
                            div()
                                .whitespace_nowrap()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_secondary))
                                .child(format!("{title} ({})", tickets.len())),
                        ),
                ),
        );

    if tickets.is_empty() {
        section = section.child(
            div()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child("None"),
        );
        return section;
    }

    for ticket in tickets {
        section = section.child(render_ticket_row(
            ticket,
            controller,
            show_repo_badge,
            kind,
            cached_runbook_steps.get(&ticket.record.id),
            colors,
            cx,
        ));
    }

    section
}

/// Renders one Ticket row with unboxed inline metadata, title, clickable runbook/deploy/status subtext opening Ticket Detail, and linked-Session `Focus` button.
fn render_ticket_row(
    ticket: &GroupedTicket,
    controller: &CockpitController,
    show_repo_badge: bool,
    kind: SectionKind,
    runbook_step: Option<&RunbookStepProgress>,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let record = &ticket.record;
    let ticket_id: TicketId = record.id.clone();
    let linked_session = ticket
        .linked_session_id
        .and_then(|session_id| controller.session(session_id));

    let header_segments = build_ticket_header_meta_segments(record, show_repo_badge);
    let subtext_segments = build_ticket_subtext_segments(
        record,
        runbook_step,
        record.is_ready_for_agent() && kind == SectionKind::Frontier,
        linked_session
            .is_none()
            .then(|| human_triage_badge_label(record))
            .flatten(),
        if kind == SectionKind::Blocked {
            ticket.active_blocker_count
        } else {
            0
        },
    );

    let detail_record = record.clone();
    let click_target = ticket_card_click_target(TicketUiSurface::DrawerRow);
    let mut row = div()
        .id(SharedString::from(format!(
            "ticket-row-{}",
            ticket_id.as_str()
        )))
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .p_2()
        .rounded_md()
        .cursor_pointer()
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(if kind == SectionKind::Active {
            rgb(colors.border_accent)
        } else {
            rgb(colors.border_subtle)
        })
        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, window, cx| {
                cx.stop_propagation();
                match click_target {
                    TicketCardClickTarget::OpenDetailModal => {
                        shell.open_ticket_detail(detail_record.clone(), window, cx);
                    }
                }
            }),
        )
        .flex()
        .flex_col()
        .gap_1()
        .child(render_ticket_subtext_row(&header_segments, colors))
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_xs()
                .line_height(px(TICKET_TITLE_LINE_HEIGHT_PX))
                .text_color(rgb(colors.text_primary))
                .child(record.display_title()),
        );

    if !subtext_segments.is_empty() {
        row = row.child(render_ticket_subtext_row(&subtext_segments, colors));
    }

    let row_actions =
        resolve_ticket_surface_actions(TicketUiSurface::DrawerRow, linked_session.is_some(), false);
    if row_actions.show_focus
        && let Some(session) = linked_session
    {
        let focus_ticket_id = ticket_id.clone();
        row = row.child(
            div()
                .w_full()
                .min_w_0()
                .pt_0p5()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "drawer-focus-ticket-{}",
                            ticket_id.as_str()
                        )))
                        .max_w_full()
                        .overflow_hidden()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(rgb(colors.bg_panel))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface_active))
                                .border_color(rgb(colors.border_accent))
                        })
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |shell, _, window, cx| {
                                cx.stop_propagation();
                                shell.focus_ticket_by_id(&focus_ticket_id, window, cx);
                            }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .size(px(TICKET_STATUS_DOT_PX))
                                .rounded_full()
                                .bg(rgb(status_color(session.status, colors))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(rgb(colors.text_secondary))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(format!("Focus {}", session.title)),
                        ),
                ),
        );
    }

    row
}

/// Renders a selectable pill button inside the Dispatch launcher for choosing a target Host or agent profile (`RULE-027`).
#[allow(clippy::too_many_arguments)]
fn render_selector_pill(
    colors: ThemeColors,
    id: String,
    label: String,
    selected: bool,
    dot_color: Option<u32>,
    muted: bool,
    on_click: impl Fn(
        &mut CockpitShell,
        &gpui::MouseDownEvent,
        &mut gpui::Window,
        &mut Context<CockpitShell>,
    ) + 'static,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let mut pill = div()
        .id(SharedString::from(id))
        .flex_shrink_0()
        .max_w_full()
        .overflow_hidden()
        .whitespace_nowrap()
        .px_2()
        .py_0p5()
        .rounded_sm()
        .cursor_pointer()
        .border_1()
        .border_color(if selected {
            rgb(colors.border_accent)
        } else {
            rgb(colors.border_subtle)
        })
        .bg(if selected {
            rgb(colors.bg_surface_active)
        } else {
            rgb(colors.bg_panel)
        })
        .flex()
        .items_center()
        .gap_1()
        .text_xs()
        .text_color(if muted {
            rgb(colors.text_muted)
        } else {
            rgb(colors.text_primary)
        })
        .on_mouse_down(MouseButton::Left, cx.listener(on_click));
    if let Some(dot) = dot_color {
        pill = pill.child(
            div()
                .flex_shrink_0()
                .w(px(TICKET_STATUS_DOT_PX))
                .h(px(TICKET_STATUS_DOT_PX))
                .rounded_full()
                .bg(rgb(dot)),
        );
    }
    pill.child(label)
}

/// Renders the inline Enter-to-go Dispatch launcher displaying Host/agent pills, branch/worktree preview, and Launch/Cancel controls.
fn render_dispatch_launcher(
    controller: &CockpitController,
    launcher: &DispatchLauncherState,
    registry: &AgentRegistry,
    installed_agents: &HashSet<String>,
    id_prefix: &'static str,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let mut host_row = div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .flex_wrap()
        .gap_1();
    for host in controller.hosts() {
        let host_id = host.id.clone();
        let label = host.id.as_str().to_string();
        let selected = launcher.selected_host_id == host_id;
        host_row = host_row.child(render_selector_pill(
            colors,
            format!("{id_prefix}-dispatch-host-{label}"),
            label,
            selected,
            None,
            false,
            move |shell, _, _window, cx| {
                shell.select_dispatch_host(host_id.clone(), cx);
            },
            cx,
        ));
    }

    let agent_entries =
        dispatch_agent_pill_entries(registry, installed_agents, &launcher.selected_agent);

    let mut agent_row = div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .flex_wrap()
        .gap_1();
    for entry in agent_entries {
        let dot_color = if entry.installed {
            Some(colors.status_running)
        } else if entry.custom_configured {
            Some(colors.accent_primary)
        } else {
            None
        };
        let muted = !(entry.selected || entry.installed || entry.custom_configured);
        let agent_for_click = entry.id.clone();
        agent_row = agent_row.child(render_selector_pill(
            colors,
            format!("{id_prefix}-dispatch-agent-{}", entry.id),
            entry.id,
            entry.selected,
            dot_color,
            muted,
            move |shell, _, _window, cx| {
                shell.select_dispatch_agent(agent_for_click.clone(), cx);
            },
            cx,
        ));
    }

    let mut panel = div()
        .id(SharedString::from(format!(
            "{id_prefix}-tickets-dispatch-launcher"
        )))
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .p_2p5()
        .rounded_md()
        .bg(rgb(colors.bg_surface_active))
        .border_1()
        .border_color(rgb(colors.border_accent))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .whitespace_nowrap()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child(format!("Dispatch #{}", launcher.ticket.number)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child("↵ Go · Esc"),
                ),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_xs()
                .line_height(px(TICKET_TITLE_LINE_HEIGHT_PX))
                .text_color(rgb(colors.text_secondary))
                .child(launcher.ticket.display_title()),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child("Host"),
                )
                .child(host_row),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child("Agent"),
                )
                .child(agent_row),
        );

    match &launcher.cached_preview {
        Ok(plan) => {
            panel = panel.child(
                div()
                    .w_full()
                    .min_w_0()
                    .p_1p5()
                    .rounded_sm()
                    .bg(rgb(colors.bg_panel))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_xs()
                            .text_color(rgb(colors.text_secondary))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(format!("Branch: {}", plan.branch_name)),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_xs()
                            .text_color(rgb(colors.text_muted))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(format!("Worktree: {}", plan.worktree_path)),
                    ),
            );
            if let Some(error) = &launcher.error {
                panel = panel.child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.status_error))
                        .child(error.clone()),
                );
            }
        }
        Err(reason) => {
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(rgb(colors.status_error))
                    .child(reason.clone()),
            );
        }
    }

    panel.child(
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap_1p5()
            .child(
                div()
                    .id(SharedString::from(format!(
                        "{id_prefix}-dispatch-cancel-button"
                    )))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(colors.bg_panel))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .text_xs()
                    .text_color(rgb(colors.text_secondary))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|shell, _, _window, cx| {
                            shell.cancel_ticket_dispatch(cx);
                        }),
                    )
                    .child("Cancel"),
            )
            .child(
                div()
                    .id(SharedString::from(format!(
                        "{id_prefix}-dispatch-confirm-button"
                    )))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .px_2p5()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(colors.accent_primary))
                    .hover(|style| style.bg(rgb(colors.accent_primary_hover)))
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(colors.text_primary))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|shell, _, window, cx| {
                            shell.confirm_ticket_dispatch(window, cx);
                        }),
                    )
                    .child(if launcher.launching {
                        "Launching…"
                    } else {
                        "Launch ↵"
                    }),
            ),
    )
}

/// Visual configuration for one scrollable column in the 4-column Tickets Kanban board modal.
struct KanbanColumnDisplay<'a> {
    /// Stable GPUI scroll container identifier.
    scroll_id: &'static str,
    /// Uppercase column header title (`FRONTIER`, `ACTIVE`, `NEEDS HUMAN`, or `BLOCKED`).
    title: &'static str,
    /// Placeholder text rendered when the column contains zero Tickets.
    empty_copy: &'static str,
    /// Accent RGB hex color for the leading column indicator dot.
    accent_color: u32,
    /// Whether the board is interactive (`Opening | Open`); suppresses stray clicks while `Closing`.
    interactive: bool,
    /// Whether each Ticket should display its repository badge.
    show_repo_badge: bool,
    /// Active cockpit theme colors.
    colors: ThemeColors,
    /// Pre-resolved live Buddy sprites keyed by `SessionId`.
    buddy_sprites: &'a HashMap<SessionId, ImageSource>,
    /// Pre-parsed `RunbookStepProgress` cache keyed by `TicketId`.
    cached_runbook_steps: &'a HashMap<TicketId, RunbookStepProgress>,
}

/// Returns the highest-priority human-triage label badge present on `record`, if any.
fn human_triage_badge_label(record: &TicketRecord) -> Option<&'static str> {
    if record.has_label(READY_FOR_HUMAN_LABEL) {
        Some(READY_FOR_HUMAN_LABEL)
    } else if record.has_label(NEEDS_TRIAGE_LABEL) {
        Some(NEEDS_TRIAGE_LABEL)
    } else if record.has_label(NEEDS_INFO_LABEL) {
        Some(NEEDS_INFO_LABEL)
    } else {
        None
    }
}

/// Renders the smooth zooming 4-column Tickets Kanban board modal overlay with active-repo scope,
/// live Buddy sprites and session telemetry, clickable Ticket Detail, linked-Session `Focus`, and safe `GitHub ↗` links.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_tickets_kanban_modal(
    controller: &CockpitController,
    state: &mut TicketsPanelState,
    buddies_state: &mut BuddiesSliverState,
    modal_state: ZoomModalState,
    viewport: ZoomModalViewport,
    now_ms: u64,
    colors: ThemeColors,
    window: &mut Window,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let progress = modal_state.visual_progress(now_ms);
    let interactive = modal_state.is_interactive();
    let anchor = compute_kanban_anchor_rect(
        viewport.width_px,
        viewport.height_px,
        viewport.right_drawer_width_px,
    );
    let target = compute_kanban_target_rect(viewport.width_px, viewport.height_px);
    let rect = ZoomSheetRect::lerp(anchor, target, progress);
    let sheet_opacity =
        (KANBAN_SHEET_MIN_OPACITY + (1.0 - KANBAN_SHEET_MIN_OPACITY) * progress).clamp(0.0, 1.0);
    let backdrop_rgba = kanban_backdrop_rgba(progress);

    let projected_buddies = buddies_state.controller.project_buddies(controller, now_ms);
    let mut buddy_sprites: HashMap<SessionId, ImageSource> =
        HashMap::with_capacity(projected_buddies.len());
    for buddy in &projected_buddies {
        if let Some(source) = resolve_buddy_sprite_source(buddy, &mut buddies_state.sprites) {
            buddy_sprites.insert(buddy.session_id, source);
        }
    }
    for evicted in buddies_state.sprites.drain_droppable_custom_images() {
        cx.drop_image(evicted, Some(window));
    }

    let watched_repos = state.watched_repos();
    let watched_repo_count = watched_repos.len();
    let effective_filter = state.effective_filter();
    let show_repo_badge = effective_filter != TicketFilter::CurrentRepo && watched_repo_count > 1;
    let scoped_repo_name = (effective_filter == TicketFilter::CurrentRepo)
        .then(|| {
            state
                .current_repo
                .as_ref()
                .map(|slug| slug.name().to_string())
        })
        .flatten();
    let loading = state.loading;
    let (sync_status_content, sync_retry_button) = render_tickets_sync_status_parts(
        state,
        watched_repo_count,
        now_ms,
        "kanban-status-retry-button",
        colors.bg_panel,
        colors,
        cx,
    );

    let mut top_banners = div().flex_shrink_0().flex().flex_col().gap_2();
    let mut has_top_banners = false;
    if let Some(notice) = &state.dispatch_notice {
        top_banners =
            top_banners.child(render_dispatch_notice_banner(notice, "kanban", colors, cx));
        has_top_banners = true;
    }
    if let Some(config_err) = &state.config_error {
        top_banners = top_banners.child(render_error_banner(config_err, colors));
        has_top_banners = true;
    }
    if let Some(status_err) = &state.status_error {
        top_banners = top_banners.child(render_error_banner(status_err, colors));
        has_top_banners = true;
    }
    if let Some(launcher) = &state.dispatch_launcher {
        top_banners = top_banners.child(render_dispatch_launcher(
            controller,
            launcher,
            &state.config.agents,
            &state.installed_agents,
            "kanban",
            colors,
            cx,
        ));
        has_top_banners = true;
    }

    let (columns, cached_runbook_steps) = state.kanban_columns_with_runbook_state(controller);
    let total_count = columns.total_count();

    let header = div()
        .flex_shrink_0()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .bg(rgb(colors.bg_window))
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
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child("Tickets Board"),
                )
                .when_some(scoped_repo_name, |row, repo_name| {
                    row.child(
                        div()
                            .id("kanban-header-repo-name")
                            .max_w_full()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .bg(rgb(colors.bg_surface))
                            .border_1()
                            .border_color(rgb(colors.border_subtle))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text_secondary))
                            .child(repo_name),
                    )
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(format!("{total_count}")),
                ),
        )
        .child(
            div()
                .overflow_hidden()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .max_w_full()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .child(sync_status_content)
                        .when_some(sync_retry_button, |pill, button| pill.child(button)),
                )
                .child(
                    div()
                        .id("kanban-refresh-button")
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .tooltip(simple_tooltip_builder("Refresh Tickets (⌘R)", colors))
                        .text_xs()
                        .text_color(rgb(colors.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.refresh_tickets(cx);
                            }),
                        )
                        .child(if loading { "Sync…" } else { "↻ Sync" }),
                )
                .child(
                    div()
                        .id("kanban-close-button")
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .border_color(rgb(colors.border_accent))
                        })
                        .tooltip(simple_tooltip_builder("Close Board (Esc)", colors))
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, window, cx| {
                                cx.stop_propagation();
                                shell.close_tickets_kanban(window, cx);
                            }),
                        )
                        .child("×")
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .child("Esc"),
                        ),
                ),
        );

    let columns_row = div()
        .id("tickets-kanban-columns-scroll")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_x_scroll()
        .p_3()
        .flex()
        .flex_row()
        .gap_3()
        .child(render_kanban_column(
            KanbanColumnDisplay {
                scroll_id: "kanban-col-frontier",
                title: "FRONTIER",
                empty_copy: "No unblocked frontier tickets",
                accent_color: colors.status_running,
                interactive,
                show_repo_badge,
                colors,
                buddy_sprites: &buddy_sprites,
                cached_runbook_steps,
            },
            &columns.frontier,
            controller,
            cx,
        ))
        .child(render_kanban_column(
            KanbanColumnDisplay {
                scroll_id: "kanban-col-active",
                title: "ACTIVE",
                empty_copy: "No active linked sessions",
                accent_color: colors.border_accent,
                interactive,
                show_repo_badge,
                colors,
                buddy_sprites: &buddy_sprites,
                cached_runbook_steps,
            },
            &columns.active,
            controller,
            cx,
        ))
        .child(render_kanban_column(
            KanbanColumnDisplay {
                scroll_id: "kanban-col-needs-human",
                title: "NEEDS HUMAN",
                empty_copy: "Nothing waiting on human review",
                accent_color: colors.status_attention,
                interactive,
                show_repo_badge,
                colors,
                buddy_sprites: &buddy_sprites,
                cached_runbook_steps,
            },
            &columns.needs_human,
            controller,
            cx,
        ))
        .child(render_kanban_column(
            KanbanColumnDisplay {
                scroll_id: "kanban-col-blocked",
                title: "BLOCKED",
                empty_copy: "No blocked tickets",
                accent_color: colors.status_error,
                interactive,
                show_repo_badge,
                colors,
                buddy_sprites: &buddy_sprites,
                cached_runbook_steps,
            },
            &columns.blocked,
            controller,
            cx,
        ));

    let sheet = div()
        .id("tickets-kanban-modal")
        .occlude()
        .absolute()
        .left(px(rect.left_px))
        .top(px(rect.top_px))
        .w(px(rect.width_px))
        .h(px(rect.height_px))
        .opacity(sheet_opacity)
        .rounded_lg()
        .bg(rgb(colors.bg_panel))
        .border_1()
        .border_color(rgb(colors.border_accent))
        .shadow_lg()
        .overflow_hidden()
        .flex()
        .flex_col()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_shell, _, _window, cx| {
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|_shell, _, _window, cx| {
                cx.stop_propagation();
            }),
        )
        .child(header)
        .when(has_top_banners, |container| {
            container.child(
                div()
                    .flex_shrink_0()
                    .px_3()
                    .pt_2p5()
                    .border_b_1()
                    .border_color(rgb(colors.border_subtle))
                    .pb_2p5()
                    .child(top_banners),
            )
        })
        .child(columns_row);

    div()
        .id("tickets-kanban-backdrop")
        .occlude()
        .absolute()
        .inset_0()
        .bg(rgba(backdrop_rgba))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.close_tickets_kanban(window, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.close_tickets_kanban(window, cx);
            }),
        )
        .child(sheet)
}

/// Renders one scrollable Kanban column container with header dot, title, count badge, and stacked Tickets.
fn render_kanban_column(
    display: KanbanColumnDisplay<'_>,
    tickets: &[KanbanTicket],
    controller: &CockpitController,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let colors = display.colors;
    let mut body = div()
        .id(display.scroll_id)
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
        .p_2()
        .flex()
        .flex_col()
        .gap_2();

    if tickets.is_empty() {
        body = body.child(
            div()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .px_2()
                .py_3()
                .rounded_md()
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child(display.empty_copy),
        );
    } else {
        for ticket in tickets {
            let linked_session = ticket
                .grouped
                .linked_session_id
                .and_then(|session_id| controller.session(session_id));
            let sprite = ticket
                .grouped
                .linked_session_id
                .and_then(|session_id| display.buddy_sprites.get(&session_id))
                .cloned();
            body = body.child(render_kanban_ticket(
                ticket,
                linked_session,
                sprite,
                &display,
                cx,
            ));
        }
    }

    div()
        .flex_1()
        .min_w(px(KANBAN_COLUMN_MIN_WIDTH_PX))
        .h_full()
        .min_h_0()
        .rounded_md()
        .bg(rgb(colors.bg_window))
        .border_1()
        .border_color(rgb(colors.border_subtle))
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(
            div()
                .flex_shrink_0()
                .px_2p5()
                .py_2()
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_shrink_0()
                                .size(px(TICKET_STATUS_DOT_PX))
                                .rounded_full()
                                .bg(rgb(display.accent_color)),
                        )
                        .child(
                            div()
                                .whitespace_nowrap()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_secondary))
                                .child(display.title),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(colors.bg_surface))
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(format!("{}", tickets.len())),
                ),
        )
        .child(body)
}

/// Formats the compact linked-Session active-subagent label (`"🤖 <N>"`), returning `None` when no subagents are active (`RULE-027`).
fn format_ticket_subagent_badge(active_subagents: Option<u16>) -> Option<String> {
    active_subagents
        .filter(|&count| count > 0)
        .map(|count| format!("\u{1f916} {count}"))
}

/// Renders the shared linked-Session buddy sprite, status dot, title, and telemetry row (`host`, context %, active sub-agents) reused across Kanban cards and Ticket Detail (`RULE-027`).
fn render_linked_session_summary(
    session: &Session,
    buddy_sprite: Option<ImageSource>,
    context_suffix: &str,
    emphasize_title: bool,
    colors: ThemeColors,
) -> Div {
    let session_dot_color = status_color(session.status, colors);
    let mut telemetry_row = div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .flex_wrap()
        .gap_x_1p5()
        .gap_y_0p5()
        .child(
            div()
                .flex_shrink_0()
                .max_w_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .px_1p5()
                .rounded_sm()
                .bg(rgb(colors.bg_panel))
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child(session.host_id.as_str().to_string()),
        );

    if let Some(percent) = session.telemetry.context_used_percent {
        telemetry_row = telemetry_row.child(
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_xs()
                .text_color(rgb(context_usage_color(
                    ContextUsageLevel::from_percent(percent),
                    colors,
                )))
                .child(format!("{percent}{context_suffix}")),
        );
    }

    if let Some(subagent_badge) = format_ticket_subagent_badge(session.telemetry.active_subagents) {
        telemetry_row = telemetry_row.child(
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_xs()
                .text_color(rgb(colors.border_accent))
                .child(subagent_badge),
        );
    }

    let title_div = div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_xs()
        .when(emphasize_title, |el| {
            el.font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.text_primary))
        })
        .when(!emphasize_title, |el| {
            el.text_color(rgb(colors.text_secondary))
        })
        .child(session.title.clone());

    div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap_2()
        .when_some(buddy_sprite, |row, source| {
            row.child(
                img(source)
                    .flex_shrink_0()
                    .size(px(KANBAN_TICKET_BUDDY_SIZE_PX)),
            )
        })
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
                        .gap_1p5()
                        .child(
                            div()
                                .flex_shrink_0()
                                .size(px(TICKET_STATUS_DOT_PX))
                                .rounded_full()
                                .bg(rgb(session_dot_color)),
                        )
                        .child(title_div),
                )
                .child(telemetry_row),
        )
}

/// Renders one Kanban Ticket tile with unboxed inline metadata and runbook/deploy/status subtext,
/// live linked-Session Buddy/telemetry row, upstream `#n` blocker subtext, and `Focus` / safe `GitHub ↗` action buttons.
fn render_kanban_ticket(
    ticket: &KanbanTicket,
    linked_session: Option<&Session>,
    buddy_sprite: Option<ImageSource>,
    display: &KanbanColumnDisplay<'_>,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let interactive = display.interactive;
    let show_repo_badge = display.show_repo_badge;
    let colors = display.colors;
    let record = &ticket.grouped.record;
    let ticket_id = record.id.clone();

    let header_segments = build_ticket_header_meta_segments(record, show_repo_badge);
    let subtext_segments = build_ticket_subtext_segments(
        record,
        display.cached_runbook_steps.get(&record.id),
        record.is_ready_for_agent()
            && linked_session.is_none()
            && ticket.grouped.active_blocker_count == 0,
        linked_session
            .is_none()
            .then(|| human_triage_badge_label(record))
            .flatten(),
        0,
    );

    let ticket_border = match linked_session.map(|session| session.status) {
        Some(SessionStatus::NeedsAttention) => colors.status_attention,
        Some(SessionStatus::Error) => colors.status_error,
        Some(SessionStatus::Running | SessionStatus::Stopped) => colors.border_accent,
        None => colors.border_subtle,
    };

    let detail_record = record.clone();
    let click_target = ticket_card_click_target(TicketUiSurface::KanbanTile);
    let mut ticket_element = div()
        .id(SharedString::from(format!(
            "kanban-ticket-{}",
            ticket_id.as_str()
        )))
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .p_2p5()
        .rounded_md()
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(rgb(ticket_border))
        .when(interactive, |card| {
            card.cursor_pointer()
                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, window, cx| {
                        cx.stop_propagation();
                        match click_target {
                            TicketCardClickTarget::OpenDetailModal => {
                                shell.open_ticket_detail(detail_record.clone(), window, cx);
                            }
                        }
                    }),
                )
        })
        .flex()
        .flex_col()
        .gap_1p5()
        .child(render_ticket_subtext_row(&header_segments, colors))
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_xs()
                .line_height(px(TICKET_TITLE_LINE_HEIGHT_PX))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.text_primary))
                .child(record.display_title()),
        );

    if !subtext_segments.is_empty() {
        ticket_element = ticket_element.child(render_ticket_subtext_row(&subtext_segments, colors));
    }

    if let Some(session) = linked_session {
        ticket_element = ticket_element.child(
            div()
                .w_full()
                .min_w_0()
                .p_1p5()
                .rounded_sm()
                .bg(rgb(colors.bg_window))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .items_center()
                .child(render_linked_session_summary(
                    session,
                    buddy_sprite,
                    "%",
                    false,
                    colors,
                )),
        );
    }

    if !ticket.open_blocker_numbers.is_empty() || ticket.grouped.active_blocker_count > 0 {
        let mut blocker_segments: Vec<TicketSubtextSegment> = ticket
            .open_blocker_numbers
            .iter()
            .map(|blocker_number| TicketSubtextSegment {
                text: format!("blocked by #{blocker_number}"),
                tone: TicketSubtextTone::Attention,
                emphasized: false,
            })
            .collect();
        let shown = u32::try_from(ticket.open_blocker_numbers.len()).unwrap_or(u32::MAX);
        if ticket.grouped.active_blocker_count > shown {
            let remaining = ticket.grouped.active_blocker_count.saturating_sub(shown);
            let label = if shown == 0 {
                format!("{remaining} blocked")
            } else {
                format!("+{remaining} blocked")
            };
            blocker_segments.push(TicketSubtextSegment {
                text: label,
                tone: TicketSubtextTone::Attention,
                emphasized: false,
            });
        }
        ticket_element = ticket_element.child(render_ticket_subtext_row(&blocker_segments, colors));
    }

    let safe_url = is_safe_openable_url(&record.url).then(|| record.url.clone());
    let tile_actions = resolve_ticket_surface_actions(
        TicketUiSurface::KanbanTile,
        linked_session.is_some(),
        safe_url.is_some(),
    );
    if tile_actions.has_any() {
        let mut actions_row = div()
            .w_full()
            .min_w_0()
            .pt_1()
            .flex()
            .items_center()
            .justify_between()
            .gap_1p5();

        if tile_actions.show_github
            && let Some(url) = safe_url
        {
            actions_row = actions_row.child(
                div()
                    .id(SharedString::from(format!(
                        "kanban-github-{}",
                        ticket_id.as_str()
                    )))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(colors.bg_panel))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .tooltip(simple_tooltip_builder("Open issue on GitHub", colors))
                    .text_xs()
                    .text_color(rgb(colors.text_secondary))
                    .when(interactive, |button| {
                        button.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.open_safe_ticket_url(&url, cx);
                            }),
                        )
                    })
                    .child("GitHub ↗"),
            );
        } else {
            actions_row = actions_row.child(div());
        }

        if tile_actions.show_focus {
            let focus_button_id = ticket_id.clone();
            actions_row = actions_row.child(
                div()
                    .id(SharedString::from(format!(
                        "kanban-focus-{}",
                        ticket_id.as_str()
                    )))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(colors.bg_surface_active))
                    .border_1()
                    .border_color(rgb(colors.border_accent))
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(colors.text_primary))
                    .when(interactive, |button| {
                        button.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |shell, _, window, cx| {
                                cx.stop_propagation();
                                shell.focus_ticket_from_kanban(&focus_button_id, window, cx);
                            }),
                        )
                    })
                    .child("Focus"),
            );
        }

        ticket_element = ticket_element.child(actions_row);
    }

    ticket_element
}

/// Maps `TicketStageTone` to its themed RGB accent hex value for the Ticket Detail status bar.
const fn ticket_stage_tone_color(tone: TicketStageTone, colors: ThemeColors) -> u32 {
    match tone {
        TicketStageTone::Closed => colors.status_stopped,
        TicketStageTone::Error => colors.status_error,
        TicketStageTone::Attention | TicketStageTone::Blocked => colors.status_attention,
        TicketStageTone::Active => colors.border_accent,
        TicketStageTone::Ready => colors.status_running,
        TicketStageTone::Open => colors.text_secondary,
    }
}

/// Renders the smooth zooming Ticket Detail pop-up modal above Kanban (and below Command Palette),
/// displaying metadata, structured runbook/triage status bar, labels, blockers, linked Session card,
/// scrollable description, and `Focus` / safe `GitHub ↗` / `Close` actions.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_ticket_detail_modal(
    controller: &CockpitController,
    state: &TicketsPanelState,
    buddies_state: &mut BuddiesSliverState,
    modal_state: &TicketDetailModalState,
    viewport: ZoomModalViewport,
    kanban_visible: bool,
    now_ms: u64,
    colors: ThemeColors,
    window: &mut Window,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let Some(record) = modal_state.resolve_record(&state.records) else {
        return div().id("ticket-detail-empty");
    };

    let progress = modal_state.visual_progress(now_ms);
    let interactive = modal_state.is_interactive();
    let anchor = compute_ticket_detail_anchor_rect(
        viewport.width_px,
        viewport.height_px,
        viewport.right_drawer_width_px,
        kanban_visible,
    );
    let target = compute_ticket_detail_target_rect(viewport.width_px, viewport.height_px);
    let rect = ZoomSheetRect::lerp(anchor, target, progress);
    let sheet_opacity =
        (KANBAN_SHEET_MIN_OPACITY + (1.0 - KANBAN_SHEET_MIN_OPACITY) * progress).clamp(0.0, 1.0);
    let backdrop_rgba = kanban_backdrop_rgba(progress);

    let linked_session = controller
        .linked_sessions_by_ticket()
        .get(&record.id)
        .copied()
        .and_then(|session_id| controller.session(session_id));

    let linked_buddy_sprite = linked_session.and_then(|session| {
        let projected = buddies_state.controller.project_buddies(controller, now_ms);
        let sprite = projected
            .iter()
            .find(|buddy| buddy.session_id == session.id)
            .and_then(|buddy| resolve_buddy_sprite_source(buddy, &mut buddies_state.sprites));
        for evicted in buddies_state.sprites.drain_droppable_custom_images() {
            cx.drop_image(evicted, Some(window));
        }
        sprite
    });

    let status_bar = project_ticket_status_bar(record, linked_session, &state.records);
    let stage_color = ticket_stage_tone_color(status_bar.stage_tone, colors);
    let ticket_id = record.id.clone();

    let mut meta_details = div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .flex_wrap()
        .gap_2();
    if let Some(author) = &record.author {
        meta_details = meta_details.child(
            div()
                .flex_shrink_0()
                .max_w_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_xs()
                .text_color(rgb(colors.text_secondary))
                .child(format!("@{author}")),
        );
    }
    if let Some(updated_summary) = &status_bar.updated_summary {
        meta_details = meta_details.child(
            div()
                .flex_shrink_0()
                .max_w_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child(updated_summary.clone()),
        );
    }
    let comments_label = if record.comment_count == 1 {
        "1 comment".to_string()
    } else {
        format!("{} comments", record.comment_count)
    };
    meta_details = meta_details.child(
        div()
            .flex_shrink_0()
            .whitespace_nowrap()
            .text_xs()
            .text_color(rgb(colors.text_muted))
            .child(comments_label),
    );

    let header = div()
        .flex_shrink_0()
        .px_4()
        .py_3()
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .bg(rgb(colors.bg_window))
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .w_full()
                .min_w_0()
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
                        .flex_wrap()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.border_accent))
                                .child(format!("#{}", record.number)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w_full()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(colors.bg_surface))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .text_xs()
                                .text_color(rgb(colors.text_secondary))
                                .child(record.repository.full_name()),
                        )
                        .when_some(record.parent_number, |row, parent| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .text_color(rgb(colors.text_muted))
                                    .child(format!("↳ #{parent}")),
                            )
                        }),
                )
                .child(
                    div()
                        .id("ticket-detail-close-x-button")
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .hover(|style| {
                            style
                                .bg(rgb(colors.bg_surface_hover))
                                .border_color(rgb(colors.border_accent))
                        })
                        .tooltip(simple_tooltip_builder("Close Ticket Detail (Esc)", colors))
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|shell, _, window, cx| {
                                cx.stop_propagation();
                                shell.close_ticket_detail(window, cx);
                            }),
                        )
                        .child("×")
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .child("Esc"),
                        ),
                ),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(colors.text_primary))
                .child(record.display_title()),
        )
        .child(meta_details);

    let mut status_bar_section = div()
        .flex_shrink_0()
        .px_4()
        .py_2p5()
        .border_b_1()
        .border_color(rgb(colors.border_subtle))
        .bg(rgb(colors.bg_surface))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap_2()
                .child(
                    div()
                        .flex_shrink_0()
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(colors.bg_panel))
                        .border_1()
                        .border_color(rgb(stage_color))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_shrink_0()
                                .size(px(TICKET_STATUS_DOT_PX))
                                .rounded_full()
                                .bg(rgb(stage_color)),
                        )
                        .child(
                            div()
                                .whitespace_nowrap()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(stage_color))
                                .child(status_bar.stage_label),
                        ),
                )
                .when_some(status_bar.sub_issues.as_ref(), |row, sub| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(colors.bg_panel))
                            .border_1()
                            .border_color(rgb(colors.border_subtle))
                            .text_xs()
                            .text_color(rgb(colors.text_secondary))
                            .child(format!("{}/{} sub-issues", sub.completed, sub.total)),
                    )
                }),
        );

    let runbook_breakdown = project_runbook_progress_popover(record);
    if let Some(runbook) = &status_bar.runbook_step {
        let active_runbook_popover = state.active_runbook_popover_ticket_id() == Some(&record.id);
        let progress_fraction = runbook_breakdown
            .as_ref()
            .and_then(RunbookProgressPopoverView::progress_fraction)
            .or_else(|| runbook.progress_fraction());
        status_bar_section = status_bar_section.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(render_detail_runbook_subtext(
                            &record.id,
                            runbook,
                            active_runbook_popover,
                            interactive,
                            colors,
                            cx,
                        ))
                        .when_some(progress_fraction, |row, fraction| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .text_color(rgb(colors.text_muted))
                                    .child(format!("{}%", (fraction * 100.0).round() as u32)),
                            )
                        }),
                )
                .when_some(progress_fraction, |section, fraction| {
                    section.child(
                        div()
                            .w_full()
                            .h(px(DETAIL_PROGRESS_BAR_HEIGHT_PX))
                            .rounded_sm()
                            .bg(rgb(colors.bg_window))
                            .overflow_hidden()
                            .child(
                                div()
                                    .w(relative(fraction))
                                    .h_full()
                                    .rounded_sm()
                                    .bg(rgb(colors.border_accent)),
                            ),
                    )
                }),
        );
    }

    let mut body_scroll = div()
        .id("ticket-detail-body-scroll")
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
        .p_4()
        .flex()
        .flex_col()
        .gap_3();

    let shown_blockers = u32::try_from(status_bar.open_blocker_numbers.len()).unwrap_or(u32::MAX);
    let extra_blocker_count = status_bar
        .active_blocker_count
        .saturating_sub(shown_blockers);

    if !record.labels.is_empty()
        || !status_bar.open_blocker_numbers.is_empty()
        || extra_blocker_count > 0
    {
        let mut chips_row = div()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_1p5();
        for label in &record.labels {
            let label_color = if label.eq_ignore_ascii_case(READY_FOR_AGENT_LABEL) {
                colors.status_running
            } else if label.eq_ignore_ascii_case(READY_FOR_HUMAN_LABEL)
                || label.eq_ignore_ascii_case(NEEDS_TRIAGE_LABEL)
                || label.eq_ignore_ascii_case(NEEDS_INFO_LABEL)
            {
                colors.status_attention
            } else if parse_runbook_step_label(label).is_some() {
                colors.border_accent
            } else {
                colors.text_secondary
            };
            chips_row = chips_row.child(
                div()
                    .flex_shrink_0()
                    .max_w_full()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .text_xs()
                    .text_color(rgb(label_color))
                    .child(label.clone()),
            );
        }
        for blocker_number in &status_bar.open_blocker_numbers {
            chips_row = chips_row.child(
                div()
                    .flex_shrink_0()
                    .max_w_full()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.status_attention))
                    .text_xs()
                    .text_color(rgb(colors.status_attention))
                    .child(format!("blocked by #{blocker_number}")),
            );
        }
        if extra_blocker_count > 0 {
            let label = if status_bar.open_blocker_numbers.is_empty() {
                format!("{extra_blocker_count} blocked")
            } else {
                format!("+{extra_blocker_count} blocked")
            };
            chips_row = chips_row.child(
                div()
                    .flex_shrink_0()
                    .max_w_full()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.status_attention))
                    .text_xs()
                    .text_color(rgb(colors.status_attention))
                    .child(label),
            );
        }
        body_scroll = body_scroll.child(chips_row);
    }

    if let Some(session) = linked_session {
        let focus_card_ticket_id = ticket_id.clone();

        body_scroll = body_scroll.child(
            div()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .p_2p5()
                .rounded_md()
                .bg(rgb(colors.bg_window))
                .border_1()
                .border_color(rgb(colors.border_accent))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(render_linked_session_summary(
                    session,
                    linked_buddy_sprite,
                    "% ctx",
                    true,
                    colors,
                ))
                .child(
                    div()
                        .id("ticket-detail-session-focus-button")
                        .flex_shrink_0()
                        .px_2p5()
                        .py_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(rgb(colors.bg_surface_active))
                        .border_1()
                        .border_color(rgb(colors.border_accent))
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text_primary))
                        .when(interactive, |button| {
                            button.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |shell, _, window, cx| {
                                    cx.stop_propagation();
                                    shell.focus_ticket_from_detail(
                                        &focus_card_ticket_id,
                                        window,
                                        cx,
                                    );
                                }),
                            )
                        })
                        .child("Focus"),
                ),
        );
    }

    if let Some(view) = &runbook_breakdown {
        let step_summary = if view.from_checklist {
            format!(
                "{}/{} checklist done",
                view.completed_count,
                view.steps.len()
            )
        } else if let Some(total) = view.progress.total_steps {
            format!("{}/{} complete", view.completed_count, total)
        } else {
            view.progress.raw_label.clone()
        };
        let steps_box = append_runbook_step_rows(
            div()
                .p_2()
                .rounded_md()
                .bg(rgb(colors.bg_window))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .flex_col()
                .gap_1(),
            &view.steps,
            colors,
        );
        body_scroll = body_scroll.child(
            div()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_muted))
                                .child("RUNBOOK PROGRESS"),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .child(step_summary),
                        ),
                )
                .child(steps_box),
        );
    }

    let description_text = if record.body.trim().is_empty() {
        "No description provided.".to_string()
    } else {
        record.body.clone()
    };
    let description_color = if record.body.trim().is_empty() {
        colors.text_muted
    } else {
        colors.text_primary
    };
    body_scroll = body_scroll.child(
        div()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(colors.text_muted))
                    .child("DESCRIPTION"),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(colors.bg_window))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .text_xs()
                    .text_color(rgb(description_color))
                    .child(description_text),
            ),
    );

    let safe_url = is_safe_openable_url(&record.url).then(|| record.url.clone());
    let detail_actions = resolve_ticket_surface_actions(
        TicketUiSurface::DetailModalFooter,
        linked_session.is_some(),
        safe_url.is_some(),
    );
    let mut footer_right = div().flex().items_center().gap_2().child(
        div()
            .id("ticket-detail-footer-close-button")
            .px_2p5()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .bg(rgb(colors.bg_surface))
            .border_1()
            .border_color(rgb(colors.border_subtle))
            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
            .text_xs()
            .text_color(rgb(colors.text_secondary))
            .when(interactive, |button| {
                button.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.close_ticket_detail(window, cx);
                    }),
                )
            })
            .child("Close"),
    );

    if detail_actions.show_focus {
        let focus_footer_ticket_id = ticket_id.clone();
        footer_right = footer_right.child(
            div()
                .id("ticket-detail-footer-focus-button")
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .bg(rgb(colors.bg_surface_active))
                .border_1()
                .border_color(rgb(colors.border_accent))
                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.text_primary))
                .when(interactive, |button| {
                    button.on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |shell, _, window, cx| {
                            cx.stop_propagation();
                            shell.focus_ticket_from_detail(&focus_footer_ticket_id, window, cx);
                        }),
                    )
                })
                .child("Focus"),
        );
    }

    let footer = div()
        .flex_shrink_0()
        .px_4()
        .py_2p5()
        .border_t_1()
        .border_color(rgb(colors.border_subtle))
        .bg(rgb(colors.bg_window))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            if detail_actions.show_github
                && let Some(url) = safe_url
            {
                div()
                    .id("ticket-detail-footer-github-button")
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .tooltip(simple_tooltip_builder("Open issue on GitHub", colors))
                    .text_xs()
                    .text_color(rgb(colors.text_secondary))
                    .when(interactive, |button| {
                        button.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |shell, _, _window, cx| {
                                cx.stop_propagation();
                                shell.open_safe_ticket_url(&url, cx);
                            }),
                        )
                    })
                    .child("GitHub ↗")
                    .into_any_element()
            } else {
                div().into_any_element()
            },
        )
        .child(footer_right);

    let sheet = div()
        .id("ticket-detail-modal")
        .occlude()
        .absolute()
        .left(px(rect.left_px))
        .top(px(rect.top_px))
        .w(px(rect.width_px))
        .h(px(rect.height_px))
        .opacity(sheet_opacity)
        .rounded_lg()
        .bg(rgb(colors.bg_panel))
        .border_1()
        .border_color(rgb(colors.border_accent))
        .shadow_lg()
        .overflow_hidden()
        .flex()
        .flex_col()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_shell, _, _window, cx| {
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|_shell, _, _window, cx| {
                cx.stop_propagation();
            }),
        )
        .child(header)
        .child(status_bar_section)
        .when_some(state.dispatch_notice.as_ref(), |modal, notice| {
            modal.child(
                div()
                    .flex_shrink_0()
                    .px_4()
                    .pt_3()
                    .child(render_dispatch_notice_banner(notice, "detail", colors, cx)),
            )
        })
        .child(body_scroll)
        .child(footer);

    div()
        .id("ticket-detail-backdrop")
        .occlude()
        .absolute()
        .inset_0()
        .bg(rgba(backdrop_rgba))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.close_ticket_detail(window, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|shell, _, window, cx| {
                cx.stop_propagation();
                shell.close_ticket_detail(window, cx);
            }),
        )
        .child(sheet)
}

/// Renders the anchored clickable runbook step-progress popover overlay above Ticket modals,
/// showing completed prior steps, the highlighted active step, remaining/skipped steps (or parsed
/// rollout checklist progress), and a transparent outside-click backdrop for dismissal.
pub(crate) fn render_runbook_step_popover(
    state: &TicketsPanelState,
    viewport: RunbookPopoverViewport,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> Option<impl IntoElement + use<>> {
    let popover = state.runbook_popover.as_ref()?;
    let view = &popover.cached_view;
    let anchor = compute_runbook_popover_anchor(popover.anchor_x_px, popover.anchor_y_px, viewport);
    let progress_fraction = view.progress_fraction();

    let summary_text = if view.from_checklist {
        format!(
            "{} · {}/{} checklist done",
            view.progress.raw_label,
            view.completed_count,
            view.steps.len()
        )
    } else if let Some(total) = view.progress.total_steps {
        format!(
            "{} · {}/{} complete",
            view.progress.raw_label, view.completed_count, total
        )
    } else {
        view.progress.raw_label.clone()
    };

    let steps_list = append_runbook_step_rows(
        div()
            .id("runbook-popover-steps-scroll")
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .gap_1(),
        &view.steps,
        colors,
    );

    let card = div()
        .id("runbook-step-popover")
        .occlude()
        .absolute()
        .left(px(anchor.left_px))
        .top(px(anchor.top_px))
        .w(px(anchor.width_px))
        .max_h(px(anchor.max_height_px))
        .rounded_lg()
        .bg(rgb(colors.bg_panel))
        .border_1()
        .border_color(rgb(colors.border_accent))
        .shadow_lg()
        .overflow_hidden()
        .flex()
        .flex_col()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_shell, _, _window, cx| {
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|_shell, _, _window, cx| {
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .flex_shrink_0()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .bg(rgb(colors.bg_window))
                .flex()
                .flex_col()
                .gap_1p5()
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
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .child(format!(
                                    "#{} · {}",
                                    popover.ticket_number,
                                    view.progress.pill_label()
                                )),
                        )
                        .child(
                            div()
                                .id("runbook-popover-close-button")
                                .flex_shrink_0()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .bg(rgb(colors.bg_surface))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .hover(|style| {
                                    style
                                        .bg(rgb(colors.bg_surface_hover))
                                        .border_color(rgb(colors.border_accent))
                                })
                                .tooltip(simple_tooltip_builder("Close (Esc)", colors))
                                .text_xs()
                                .text_color(rgb(colors.text_secondary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        cx.stop_propagation();
                                        shell.dismiss_runbook_popover(cx);
                                    }),
                                )
                                .child("×"),
                        ),
                )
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
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .child(summary_text),
                        )
                        .when_some(progress_fraction, |row, fraction| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .text_color(rgb(colors.text_muted))
                                    .child(format!("{}%", (fraction * 100.0).round() as u32)),
                            )
                        }),
                )
                .when_some(progress_fraction, |header, fraction| {
                    header.child(
                        div()
                            .w_full()
                            .h(px(DETAIL_PROGRESS_BAR_HEIGHT_PX))
                            .rounded_sm()
                            .bg(rgb(colors.bg_surface))
                            .overflow_hidden()
                            .child(
                                div()
                                    .w(relative(fraction))
                                    .h_full()
                                    .rounded_sm()
                                    .bg(rgb(colors.border_accent)),
                            ),
                    )
                }),
        )
        .child(steps_list)
        .when(view.progress.total_steps.is_none(), |panel| {
            panel.child(
                div()
                    .flex_shrink_0()
                    .px_3()
                    .py_1p5()
                    .border_t_1()
                    .border_color(rgb(colors.border_subtle))
                    .bg(rgb(colors.bg_window))
                    .text_xs()
                    .text_color(rgb(colors.text_muted))
                    .child("Custom runbook step · total steps not specified"),
            )
        });

    Some(
        div()
            .id("runbook-step-popover-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|shell, _, _window, cx| {
                    cx.stop_propagation();
                    shell.dismiss_runbook_popover(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|shell, _, _window, cx| {
                    cx.stop_propagation();
                    shell.dismiss_runbook_popover(cx);
                }),
            )
            .child(card),
    )
}

#[cfg(test)]
mod tests {
    use owo_mux_core::{
        CoreError, HostId, RepoSlug, TICKET_SPINNER_FRAME_DURATION_MS, TicketFilter,
        TicketSyncPhase, TicketsConfig,
    };

    use super::TicketsPanelState;

    #[test]
    fn watched_repos_includes_remote_discovered_repos_without_polluting_local_paths()
    -> Result<(), CoreError> {
        let mut state = TicketsPanelState::new(TicketsConfig::default(), None);
        let remote_repo = RepoSlug::parse("constdecimalserrno/remote-only")?;
        state.discovered_repos.insert(remote_repo.clone());

        assert_eq!(state.watched_repos(), vec![remote_repo.clone()]);
        assert_eq!(
            state.resolve_repo_root_for_host(&remote_repo, Some(&owo_mux_core::HostKind::Local)),
            None
        );
        Ok(())
    }

    #[test]
    fn update_loading_flag_tracks_only_active_session_lookup_in_current_repo_mode()
    -> Result<(), CoreError> {
        let mut state = TicketsPanelState::new(TicketsConfig::default(), None);
        state.filter = TicketFilter::CurrentRepo;

        let active_key = (HostId::new("devbox"), "/workspace/a".to_string());
        let other_key = (HostId::new("devbox"), "/workspace/b".to_string());
        state.in_flight_dir_lookups.insert(other_key);

        state.update_loading_flag(Some(&active_key));
        assert!(!state.loading);

        state.in_flight_dir_lookups.insert(active_key.clone());
        state.update_loading_flag(Some(&active_key));
        assert!(state.loading);
        assert_eq!(
            state.sync_phase,
            TicketSyncPhase::DiscoveringRepos { target_count: 1 }
        );

        state.current_repo = Some(RepoSlug::parse("constdecimalserrno/a")?);
        state.update_loading_flag(Some(&active_key));
        assert!(!state.loading);
        assert_eq!(state.sync_phase, TicketSyncPhase::Idle);
        assert!(state.has_watched_repos());
        Ok(())
    }

    #[test]
    fn effective_last_synced_at_ms_tracks_current_repo_freshness_independently()
    -> Result<(), CoreError> {
        let mut state = TicketsPanelState::new(TicketsConfig::default(), None);
        let repo_a = RepoSlug::parse("owo-workshop/alpha")?;
        let repo_b = RepoSlug::parse("owo-workshop/beta")?;

        state.record_repo_synced(&repo_a, 10_000);
        assert_eq!(state.effective_last_synced_at_ms(), None);

        state.filter = TicketFilter::AllWatchedRepos;
        assert_eq!(state.effective_last_synced_at_ms(), Some(10_000));

        state.filter = TicketFilter::CurrentRepo;
        state.current_repo = Some(repo_b.clone());
        assert_eq!(state.effective_last_synced_at_ms(), None);

        state.current_repo = Some(repo_a);
        assert_eq!(state.effective_last_synced_at_ms(), Some(10_000));

        state.record_repo_synced(&repo_b, 25_000);
        state.current_repo = Some(repo_b);
        assert_eq!(state.effective_last_synced_at_ms(), Some(25_000));
        state.filter = TicketFilter::AllWatchedRepos;
        assert_eq!(state.effective_last_synced_at_ms(), Some(25_000));
        Ok(())
    }

    #[test]
    fn poll_status_bar_changed_repaints_only_when_visible_and_on_frame_or_bucket_change()
    -> Result<(), CoreError> {
        let mut state = TicketsPanelState::new(TicketsConfig::default(), None);
        let repo = RepoSlug::parse("owo-workshop/owo-mux")?;

        state.sync_phase = TicketSyncPhase::SyncingRepos {
            completed: 0,
            total: 2,
            current_repo: Some(repo.clone()),
        };
        assert!(!state.poll_status_bar_changed_if_visible(false, true, 0));
        assert!(!state.poll_status_bar_changed_if_visible(true, false, 0));
        assert!(state.poll_status_bar_changed_if_visible(true, true, 0));
        assert!(!state.poll_status_bar_changed_if_visible(
            true,
            true,
            TICKET_SPINNER_FRAME_DURATION_MS - 1
        ));
        assert!(state.poll_status_bar_changed_if_visible(
            true,
            true,
            TICKET_SPINNER_FRAME_DURATION_MS
        ));

        state.sync_phase = TicketSyncPhase::Idle;
        state.record_repo_synced(&repo, 1_000);
        assert!(!state.poll_status_bar_changed_if_visible(true, true, 16_000));

        state.current_repo = Some(repo.clone());
        assert!(state.poll_status_bar_changed_if_visible(true, true, 1_500));
        assert!(!state.poll_status_bar_changed_if_visible(true, true, 15_999));
        assert!(state.poll_status_bar_changed_if_visible(true, true, 16_000));
        assert!(!state.poll_status_bar_changed_if_visible(true, true, 30_000));
        assert!(state.poll_status_bar_changed_if_visible(true, true, 61_000));

        state.status_error = Some("rate limit exceeded".into());
        assert!(!state.poll_status_bar_changed_if_visible(true, true, 121_000));

        let other_repo = RepoSlug::parse("owo-workshop/other")?;
        state.status_error = None;
        state.filter = TicketFilter::CurrentRepo;
        state.current_repo = Some(repo);
        assert!(state.poll_status_bar_changed_if_visible(true, true, 61_000));
        state.record_repo_synced(&other_repo, 62_000);
        assert!(!state.poll_status_bar_changed_if_visible(true, true, 62_500));
        Ok(())
    }

    #[test]
    fn zoom_modal_state_transitions_and_ease_out_cubic_boundaries() {
        use super::{
            ZOOM_MODAL_CLOSE_DURATION_MS, ZOOM_MODAL_OPEN_DURATION_MS, ZoomModalState,
            ease_out_cubic,
        };

        assert_eq!(ZOOM_MODAL_OPEN_DURATION_MS, 200);
        assert_eq!(ZOOM_MODAL_CLOSE_DURATION_MS, 160);
        assert_eq!(ease_out_cubic(-1.0), 0.0);
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert!((ease_out_cubic(0.5) - 0.875).abs() < 1e-6);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert_eq!(ease_out_cubic(2.0), 1.0);
        assert_eq!(ease_out_cubic(f32::NAN), 1.0);

        let mut modal = ZoomModalState::Closed;
        assert!(!modal.is_visible());
        assert!(!modal.is_animating());
        assert_eq!(modal.visual_progress(0), 0.0);

        modal.start_open(1_000);
        assert!(modal.is_visible());
        assert!(modal.is_animating());
        assert_eq!(modal.visual_progress(1_000), 0.0);
        assert!((modal.visual_progress(1_100) - 0.875).abs() < 1e-6);
        assert!(!modal.advance(1_199));
        assert!(modal.is_animating());
        assert!(modal.advance(1_200));
        assert_eq!(modal, ZoomModalState::Open);
        assert!(modal.is_visible());
        assert!(!modal.is_animating());
        assert_eq!(modal.visual_progress(1_200), 1.0);

        modal.start_close(2_000);
        assert!(modal.is_visible());
        assert!(modal.is_animating());
        assert_eq!(modal.visual_progress(2_000), 1.0);
        assert!((modal.visual_progress(2_080) - 0.125).abs() < 1e-6);
        assert!(!modal.advance(2_159));
        assert!(modal.is_visible());
        assert!(modal.advance(2_160));
        assert_eq!(modal, ZoomModalState::Closed);
        assert!(!modal.is_visible());
        assert!(!modal.is_animating());
        assert_eq!(modal.visual_progress(2_160), 0.0);
    }

    #[test]
    fn zoom_modal_state_mid_flight_reversal_and_blur_snap() {
        use super::ZoomModalState;

        let mut modal = ZoomModalState::Closed;
        modal.start_open(0);
        let progress_at_50 = modal.visual_progress(50);
        assert!(progress_at_50 > 0.5 && progress_at_50 < 0.7);

        modal.start_close(50);
        assert!(modal.is_animating());
        assert!((modal.visual_progress(50) - progress_at_50).abs() < 1e-6);
        let progress_at_80 = modal.visual_progress(80);
        assert!(progress_at_80 < progress_at_50 && progress_at_80 > 0.0);

        modal.start_open(80);
        assert!(modal.is_animating());
        assert!((modal.visual_progress(80) - progress_at_80).abs() < 1e-6);
        assert!(modal.advance(400));
        assert_eq!(modal, ZoomModalState::Open);

        modal.start_close(500);
        assert!(modal.snap_on_blur());
        assert_eq!(modal, ZoomModalState::Closed);
        assert!(!modal.snap_on_blur());

        modal.start_open(600);
        assert!(modal.snap_on_blur());
        assert_eq!(modal, ZoomModalState::Open);
        assert!(!modal.snap_on_blur());
    }

    #[test]
    fn zoom_sheet_rect_clamps_narrow_viewports_and_interpolates_from_anchor_to_target() {
        use super::{
            ZoomSheetRect, compute_kanban_anchor_rect, compute_kanban_target_rect,
            compute_ticket_detail_anchor_rect, compute_ticket_detail_target_rect,
            kanban_backdrop_rgba,
        };

        let anchor = compute_kanban_anchor_rect(1360.0, 860.0, Some(296.0));
        let target = compute_kanban_target_rect(1360.0, 860.0);
        assert!((anchor.left_px - (1360.0 - 296.0)).abs() < 1e-4);
        assert_eq!(anchor.width_px, 296.0);
        assert!(target.width_px <= 1280.0 && target.width_px >= 1000.0);
        assert!(target.left_px >= 28.0);
        assert!(target.top_px >= 28.0);
        assert_eq!(ZoomSheetRect::lerp(anchor, target, 0.0), anchor);
        assert_eq!(ZoomSheetRect::lerp(anchor, target, 1.0), target);

        let mid = ZoomSheetRect::lerp(anchor, target, 0.5);
        assert!((mid.width_px - (anchor.width_px + target.width_px) * 0.5).abs() < 1e-4);

        let narrow_target = compute_kanban_target_rect(360.0, 260.0);
        assert!(narrow_target.left_px >= 0.0);
        assert!(narrow_target.top_px >= 0.0);
        assert!(narrow_target.left_px + narrow_target.width_px <= 360.0 + 1e-4);
        assert!(narrow_target.top_px + narrow_target.height_px <= 260.0 + 1e-4);

        let fallback_anchor = compute_kanban_anchor_rect(1360.0, 860.0, None);
        assert!(fallback_anchor.left_px > 900.0);
        assert!(fallback_anchor.left_px + fallback_anchor.width_px <= 1360.0);

        let detail_target = compute_ticket_detail_target_rect(1360.0, 860.0);
        assert!((detail_target.width_px - 760.0).abs() < 1e-4);
        assert!((detail_target.height_px - 700.0).abs() < 1e-4);

        let detail_from_kanban =
            compute_ticket_detail_anchor_rect(1360.0, 860.0, Some(296.0), true);
        assert!(detail_from_kanban.width_px < detail_target.width_px);
        assert!(detail_from_kanban.left_px > detail_target.left_px);

        let detail_from_drawer =
            compute_ticket_detail_anchor_rect(1360.0, 860.0, Some(296.0), false);
        assert_eq!(detail_from_drawer, anchor);

        let degenerate = compute_kanban_target_rect(f32::NAN, -20.0);
        assert!(degenerate.left_px.is_finite() && degenerate.width_px.is_finite());
        assert!(degenerate.width_px > 0.0 && degenerate.height_px > 0.0);

        assert_eq!(kanban_backdrop_rgba(0.0), 0x0000_0000);
        assert_eq!(kanban_backdrop_rgba(1.0), 0x0000_0080);
        assert!(kanban_backdrop_rgba(0.5) > 0 && kanban_backdrop_rgba(0.5) < 0x0000_0080);
        assert_eq!(kanban_backdrop_rgba(f32::NAN), 0x0000_0000);
    }

    #[test]
    fn tickets_header_title_and_effective_filter_preserve_strict_current_repo_scope()
    -> Result<(), CoreError> {
        use super::tickets_header_title;

        let mut state = TicketsPanelState::new(TicketsConfig::default(), None);
        assert_eq!(state.filter, TicketFilter::CurrentRepo);
        assert_eq!(state.effective_filter(), TicketFilter::CurrentRepo);
        assert_eq!(
            tickets_header_title(state.effective_filter(), state.current_repo.as_ref()),
            "Tickets"
        );

        let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
        state.current_repo = Some(repo.clone());
        assert_eq!(state.effective_filter(), TicketFilter::CurrentRepo);
        assert_eq!(
            tickets_header_title(state.effective_filter(), state.current_repo.as_ref()),
            "owo-mux"
        );

        state.filter = TicketFilter::AllWatchedRepos;
        assert_eq!(state.effective_filter(), TicketFilter::AllWatchedRepos);
        assert_eq!(
            tickets_header_title(state.effective_filter(), state.current_repo.as_ref()),
            "Tickets"
        );
        Ok(())
    }

    #[test]
    fn ticket_detail_modal_state_resolves_live_record_falls_back_and_clears_on_close()
    -> Result<(), CoreError> {
        use super::{TicketDetailModalState, ZoomModalState};
        use owo_mux_core::TicketRecord;

        let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
        let mut record = TicketRecord {
            id: repo.ticket_id(136),
            repository: repo.clone(),
            number: 136,
            title: "Original title".into(),
            url: "https://github.com/owo-workshop/owo-mux/issues/136".into(),
            body: "Initial body".into(),
            labels: vec!["ready-for-agent".into()],
            assignees: Vec::new(),
            is_open: true,
            parent_number: None,
            sub_issue_total: 0,
            sub_issue_completed: 0,
            open_blocker_count: 0,
            blocked_by_numbers: Vec::new(),
            updated_at: Some("2026-12-02T17:15:30Z".into()),
            author: Some("constdecimalserrno".into()),
            comment_count: 2,
        };

        let mut modal = TicketDetailModalState::default();
        assert!(!modal.is_visible());
        assert!(!modal.is_animating());

        modal.open(record.clone(), 1_000);
        assert!(modal.is_visible());
        assert!(modal.is_animating());
        assert!(modal.is_interactive());

        record.title = "Updated live title".into();
        let live_records = vec![record.clone()];
        assert_eq!(
            modal
                .resolve_record(&live_records)
                .map(|r| r.title.as_str()),
            Some("Updated live title")
        );
        assert_eq!(
            modal.resolve_record(&[]).map(|r| r.title.as_str()),
            Some("Original title")
        );

        assert!(modal.advance(1_200));
        assert_eq!(modal.zoom, ZoomModalState::Open);
        assert!(!modal.is_animating());

        modal.close(2_000);
        assert!(modal.is_visible());
        assert!(modal.is_animating());
        assert!(!modal.is_interactive());
        assert!(modal.advance(2_160));
        assert!(!modal.is_visible());
        assert_eq!(modal.ticket_id, None);
        assert_eq!(modal.fallback_record, None);
        Ok(())
    }

    #[test]
    fn kanban_columns_cache_reuses_projection_and_invalidates_on_live_session_status_change()
    -> Result<(), CoreError> {
        use owo_mux_core::{CockpitController, Host, SessionStatus, TicketRecord, TicketState};

        let mut controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let session_id =
            controller.create_session(&HostId::new("local"), "Issue #103".into(), None)?;
        let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
        let ticket_id = repo.ticket_id(103);
        let record = TicketRecord {
            id: ticket_id.clone(),
            repository: repo.clone(),
            number: 103,
            title: "Kanban board".into(),
            url: "https://github.com/owo-workshop/owo-mux/issues/103".into(),
            body: String::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
            is_open: true,
            parent_number: None,
            sub_issue_total: 0,
            sub_issue_completed: 0,
            open_blocker_count: 0,
            blocked_by_numbers: Vec::new(),
            updated_at: None,
            author: None,
            comment_count: 0,
        };
        controller.sync_tickets(vec![record.to_domain_ticket(TicketState::Frontier, None)]);
        controller.link_session_to_ticket(session_id, ticket_id, None)?;

        let mut state = TicketsPanelState::new(TicketsConfig::default(), None);
        state.current_repo = Some(repo);
        state.records.push(record);
        state.rebuild_grouped(&controller);

        {
            let columns = state.kanban_columns(&controller);
            assert_eq!(columns.active.len(), 1);
            assert!(columns.needs_human.is_empty());
        }

        controller.set_session_status(session_id, SessionStatus::NeedsAttention)?;
        {
            let columns = state.kanban_columns(&controller);
            assert!(columns.active.is_empty());
            assert_eq!(columns.needs_human.len(), 1);
        }
        Ok(())
    }

    #[test]
    fn ticket_ui_surfaces_omit_dispatch_button_while_preserving_focus_and_github() {
        use super::{TicketSurfaceActions, TicketUiSurface, resolve_ticket_surface_actions};

        let cases = [
            (
                TicketUiSurface::DrawerRow,
                false,
                false,
                TicketSurfaceActions {
                    show_github: false,
                    show_focus: false,
                },
                false,
            ),
            (
                TicketUiSurface::DrawerRow,
                false,
                true,
                TicketSurfaceActions {
                    show_github: false,
                    show_focus: false,
                },
                false,
            ),
            (
                TicketUiSurface::DrawerRow,
                true,
                false,
                TicketSurfaceActions {
                    show_github: false,
                    show_focus: true,
                },
                true,
            ),
            (
                TicketUiSurface::DrawerRow,
                true,
                true,
                TicketSurfaceActions {
                    show_github: false,
                    show_focus: true,
                },
                true,
            ),
            (
                TicketUiSurface::KanbanTile,
                false,
                false,
                TicketSurfaceActions {
                    show_github: false,
                    show_focus: false,
                },
                false,
            ),
            (
                TicketUiSurface::KanbanTile,
                false,
                true,
                TicketSurfaceActions {
                    show_github: true,
                    show_focus: false,
                },
                true,
            ),
            (
                TicketUiSurface::KanbanTile,
                true,
                false,
                TicketSurfaceActions {
                    show_github: false,
                    show_focus: true,
                },
                true,
            ),
            (
                TicketUiSurface::KanbanTile,
                true,
                true,
                TicketSurfaceActions {
                    show_github: true,
                    show_focus: true,
                },
                true,
            ),
            (
                TicketUiSurface::DetailModalFooter,
                false,
                false,
                TicketSurfaceActions {
                    show_github: false,
                    show_focus: false,
                },
                false,
            ),
            (
                TicketUiSurface::DetailModalFooter,
                false,
                true,
                TicketSurfaceActions {
                    show_github: true,
                    show_focus: false,
                },
                true,
            ),
            (
                TicketUiSurface::DetailModalFooter,
                true,
                false,
                TicketSurfaceActions {
                    show_github: false,
                    show_focus: true,
                },
                true,
            ),
            (
                TicketUiSurface::DetailModalFooter,
                true,
                true,
                TicketSurfaceActions {
                    show_github: true,
                    show_focus: true,
                },
                true,
            ),
        ];

        for (surface, has_linked_session, has_safe_url, expected, expected_any) in cases {
            let actual = resolve_ticket_surface_actions(surface, has_linked_session, has_safe_url);
            assert_eq!(actual, expected);
            assert_eq!(actual.has_any(), expected_any);
        }
    }

    #[test]
    fn dispatch_launcher_backend_state_remains_intact_without_ticket_ui_dispatch_buttons()
    -> Result<(), CoreError> {
        use owo_mux_core::{CockpitController, Host, TicketRecord};

        let controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let repo = RepoSlug::parse("OwO-Workshop/owo-mux")?;
        let record = TicketRecord {
            id: repo.ticket_id(174),
            repository: repo.clone(),
            number: 174,
            title: "Remove Dispatch button from Tickets UI".into(),
            url: "https://github.com/OwO-Workshop/owo-mux/issues/174".into(),
            body: String::new(),
            labels: vec!["ready-for-agent".into()],
            assignees: Vec::new(),
            is_open: true,
            parent_number: None,
            sub_issue_total: 0,
            sub_issue_completed: 0,
            open_blocker_count: 0,
            blocked_by_numbers: Vec::new(),
            updated_at: None,
            author: None,
            comment_count: 0,
        };

        let mut state = TicketsPanelState::new(TicketsConfig::default(), None);
        assert!(!state.has_open_dispatch_launcher());
        state.open_dispatch_launcher(record, &controller);
        assert!(state.has_open_dispatch_launcher());
        assert_eq!(
            state
                .dispatch_launcher
                .as_ref()
                .map(|launcher| launcher.ticket.number),
            Some(174)
        );
        state.cancel_dispatch();
        assert!(!state.has_open_dispatch_launcher());
        Ok(())
    }

    #[test]
    fn runbook_popover_state_toggles_switches_refuses_unlabeled_prunes_and_clamps_anchor()
    -> Result<(), CoreError> {
        use super::{RunbookPopoverViewport, compute_runbook_popover_anchor};
        use owo_mux_core::{CockpitController, Host, TicketRecord};

        let controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let repo = RepoSlug::parse("OwO-Workshop/owo-mux")?;
        let plain_ticket = TicketRecord {
            id: repo.ticket_id(166),
            repository: repo.clone(),
            number: 166,
            title: "Plain ticket without runbook".into(),
            url: "https://github.com/OwO-Workshop/owo-mux/issues/166".into(),
            body: "## Rollout\n- [x] 1. Plan\n".into(),
            labels: vec!["ready-for-agent".into()],
            assignees: Vec::new(),
            is_open: true,
            parent_number: None,
            sub_issue_total: 0,
            sub_issue_completed: 0,
            open_blocker_count: 0,
            blocked_by_numbers: Vec::new(),
            updated_at: None,
            author: None,
            comment_count: 0,
        };
        let mut runbook_ticket_a = plain_ticket.clone();
        runbook_ticket_a.id = repo.ticket_id(167);
        runbook_ticket_a.number = 167;
        runbook_ticket_a.title = "Runbook pill".into();
        runbook_ticket_a.labels = vec!["runbook:03-implement".into()];

        let mut runbook_ticket_b = runbook_ticket_a.clone();
        runbook_ticket_b.id = repo.ticket_id(168);
        runbook_ticket_b.number = 168;
        runbook_ticket_b.labels = vec!["runbook:14-canary".into()];

        let mut state = TicketsPanelState::new(TicketsConfig::default(), None);
        assert!(!state.has_open_runbook_popover());
        assert_eq!(state.active_runbook_popover_ticket_id(), None);

        assert!(!state.toggle_runbook_popover(&plain_ticket, 400.0, 200.0));
        assert!(!state.has_open_runbook_popover());

        state.records = vec![plain_ticket.clone(), runbook_ticket_a.clone()];
        state.rebuild_grouped(&controller);
        assert_eq!(state.cached_runbook_steps.get(&plain_ticket.id), None);
        assert_eq!(
            state
                .cached_runbook_steps
                .get(&runbook_ticket_a.id)
                .map(|step| step.step_number),
            Some(3)
        );

        assert!(state.toggle_runbook_popover(&runbook_ticket_a, 1200.0, 180.0));
        assert!(state.has_open_runbook_popover());
        assert_eq!(
            state.active_runbook_popover_ticket_id(),
            Some(&runbook_ticket_a.id)
        );

        let mut updated_a = runbook_ticket_a.clone();
        updated_a.labels = vec!["runbook:04-reviews".into()];
        state.records = vec![plain_ticket.clone(), updated_a];
        state.rebuild_grouped(&controller);
        assert_eq!(
            state.runbook_popover.as_ref().map(|popover| popover
                .cached_view
                .progress
                .raw_label
                .as_str()),
            Some("runbook:04-reviews")
        );

        let mut stripped_a = runbook_ticket_a.clone();
        stripped_a.labels = vec!["ready-for-agent".into()];
        state.records = vec![plain_ticket, stripped_a];
        state.rebuild_grouped(&controller);
        assert!(!state.has_open_runbook_popover());
        assert_eq!(state.cached_runbook_steps.get(&runbook_ticket_a.id), None);

        assert!(state.toggle_runbook_popover(&runbook_ticket_b, 600.0, 300.0));
        assert_eq!(
            state.active_runbook_popover_ticket_id(),
            Some(&runbook_ticket_b.id)
        );

        assert!(!state.toggle_runbook_popover(&runbook_ticket_b, 600.0, 300.0));
        assert!(!state.has_open_runbook_popover());

        assert!(state.toggle_runbook_popover(&runbook_ticket_a, 100.0, 100.0));
        assert!(state.dismiss_runbook_popover());
        assert!(!state.dismiss_runbook_popover());

        let right_edge_anchor = compute_runbook_popover_anchor(
            1350.0,
            820.0,
            RunbookPopoverViewport {
                width_px: 1360.0,
                height_px: 860.0,
                ambient_visible: true,
            },
        );
        assert!(right_edge_anchor.left_px >= 12.0);
        assert!(right_edge_anchor.left_px + right_edge_anchor.width_px <= 1360.0 - 12.0 + 1e-3);
        assert!(right_edge_anchor.top_px >= crate::theme::AMBIENT_SLIVER_HEIGHT_PX + 12.0);
        assert!(right_edge_anchor.top_px + right_edge_anchor.max_height_px <= 860.0 - 12.0 + 1e-3);

        let narrow_anchor = compute_runbook_popover_anchor(
            f32::NAN,
            -50.0,
            RunbookPopoverViewport {
                width_px: 240.0,
                height_px: 200.0,
                ambient_visible: false,
            },
        );
        assert!(narrow_anchor.left_px.is_finite() && narrow_anchor.top_px.is_finite());
        assert!(narrow_anchor.width_px <= 240.0);
        assert!(narrow_anchor.max_height_px > 0.0 && narrow_anchor.max_height_px <= 200.0);
        Ok(())
    }

    #[test]
    fn dispatch_launcher_pills_and_default_agent_populate_dynamically_from_agent_registry()
    -> Result<(), owo_mux_core::CoreError> {
        use std::time::{SystemTime, UNIX_EPOCH};

        let config = owo_mux_core::parse_tickets_config(
            r#"
[repos]
"owo-workshop/owo-mux" = "/workspace/owo-mux"

[agents.mybot]
command = "mybot-bin"
prompt_args = ["--work", "{prompt}"]
"#,
        )?;

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let temp_bin_dir = std::env::temp_dir().join(format!("owo-mux-agent-detect-{unique}"));
        std::fs::create_dir_all(&temp_bin_dir).map_err(|err| {
            owo_mux_core::CoreError::backend("create temp bin dir", err.to_string())
        })?;

        let codex_bin = temp_bin_dir.join("codex");
        let mybot_bin = temp_bin_dir.join("mybot-bin");
        let non_exec_aider = temp_bin_dir.join("aider");
        std::fs::write(&codex_bin, "#!/bin/sh\n")
            .map_err(|err| owo_mux_core::CoreError::backend("write codex bin", err.to_string()))?;
        std::fs::write(&mybot_bin, "#!/bin/sh\n")
            .map_err(|err| owo_mux_core::CoreError::backend("write mybot bin", err.to_string()))?;
        std::fs::write(&non_exec_aider, "not executable")
            .map_err(|err| owo_mux_core::CoreError::backend("write aider file", err.to_string()))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&codex_bin, std::fs::Permissions::from_mode(0o755))
                .map_err(|err| owo_mux_core::CoreError::backend("chmod codex", err.to_string()))?;
            std::fs::set_permissions(&mybot_bin, std::fs::Permissions::from_mode(0o755))
                .map_err(|err| owo_mux_core::CoreError::backend("chmod mybot", err.to_string()))?;
            std::fs::set_permissions(&non_exec_aider, std::fs::Permissions::from_mode(0o644))
                .map_err(|err| owo_mux_core::CoreError::backend("chmod aider", err.to_string()))?;
        }

        let detected = super::detect_installed_agents_in_dirs(
            &config.agents,
            &[std::path::PathBuf::new(), temp_bin_dir.clone()],
        );
        let _ = std::fs::remove_dir_all(&temp_bin_dir);

        assert!(detected.contains("codex"));
        assert!(detected.contains("mybot"));
        assert!(!detected.contains("aider"));

        let mut state = TicketsPanelState::new(config, None);
        state.installed_agents = detected;
        assert_eq!(state.resolved_default_agent(), "codex");

        let pills = super::dispatch_agent_pill_entries(
            &state.config.agents,
            &state.installed_agents,
            "mybot",
        );
        let pill_ids: Vec<&str> = pills.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(
            pill_ids,
            vec![
                "agy", "claude", "codex", "opencode", "goose", "crush", "aider", "zsh", "mybot"
            ]
        );
        let mybot_pill = pills
            .iter()
            .find(|entry| entry.id == "mybot")
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing mybot pill"))?;
        assert!(mybot_pill.selected);
        assert!(mybot_pill.installed);
        assert!(mybot_pill.custom_configured);

        let repo = RepoSlug::parse("owo-workshop/owo-mux")?;
        let ticket = owo_mux_core::TicketRecord {
            id: repo.ticket_id(155),
            repository: repo,
            number: 155,
            title: "Agent-agnostic profiles".into(),
            url: "https://github.com/owo-workshop/owo-mux/issues/155".into(),
            body: String::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
            is_open: true,
            parent_number: None,
            sub_issue_total: 0,
            sub_issue_completed: 0,
            open_blocker_count: 0,
            blocked_by_numbers: Vec::new(),
            updated_at: None,
            author: None,
            comment_count: 0,
        };
        let controller = owo_mux_core::CockpitController::new(owo_mux_core::Host::local(
            HostId::new("local"),
            "Local",
        ));
        state.open_dispatch_launcher(ticket, &controller);
        let launcher = state
            .dispatch_launcher
            .as_mut()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "launcher not opened"))?;
        assert_eq!(launcher.selected_agent, "codex");

        launcher.selected_agent = "mybot".into();
        launcher.recompute_preview(&state.config.agents);
        let plan = launcher
            .cached_preview
            .as_ref()
            .map_err(|err| owo_mux_core::CoreError::backend("test", err.clone()))?;
        assert_eq!(plan.agent_command, "mybot-bin");
        assert_eq!(plan.agent_args.len(), 2);
        assert_eq!(plan.agent_args[0], "--work");
        assert!(plan.agent_args[1].contains("Agent-agnostic profiles"));
        Ok(())
    }

    #[test]
    fn ticket_subtext_projects_runbook_deploy_ready_triage_and_blocked_without_duplicates()
    -> Result<(), owo_mux_core::CoreError> {
        use super::{
            TicketSubtextSegment, TicketSubtextTone, build_ticket_header_meta_segments,
            build_ticket_subtext_segments, format_deploy_status_label,
        };
        use owo_mux_core::TicketRecord;

        assert_eq!(format_deploy_status_label("deploy"), Some("Deploy".into()));
        assert_eq!(
            format_deploy_status_label("deploy:staging"),
            Some("Deploy: staging".into())
        );
        assert_eq!(
            format_deploy_status_label("DEPLOY-prod"),
            Some("Deploy: prod".into())
        );
        assert_eq!(format_deploy_status_label("deploy:"), None);
        assert_eq!(format_deploy_status_label("ready-for-agent"), None);

        let repo = RepoSlug::parse("OwO-Workshop/owo-mux")?;
        let mut record = TicketRecord {
            id: repo.ticket_id(219),
            repository: repo.clone(),
            number: 219,
            title: "Replace pills with subtext".into(),
            url: "https://github.com/OwO-Workshop/owo-mux/issues/219".into(),
            body: String::new(),
            labels: vec![
                "runbook:03-implement".into(),
                "deploy".into(),
                "ready-for-agent".into(),
            ],
            assignees: Vec::new(),
            is_open: true,
            parent_number: Some(200),
            sub_issue_total: 4,
            sub_issue_completed: 2,
            open_blocker_count: 2,
            blocked_by_numbers: vec![198, 199],
            updated_at: None,
            author: None,
            comment_count: 0,
        };

        let header = build_ticket_header_meta_segments(&record, true);
        assert_eq!(
            header,
            vec![
                TicketSubtextSegment {
                    text: "#219".into(),
                    tone: TicketSubtextTone::Muted,
                    emphasized: true,
                },
                TicketSubtextSegment {
                    text: "owo-mux".into(),
                    tone: TicketSubtextTone::Muted,
                    emphasized: false,
                },
                TicketSubtextSegment {
                    text: "2/4 sub".into(),
                    tone: TicketSubtextTone::Secondary,
                    emphasized: false,
                },
                TicketSubtextSegment {
                    text: "↳ #200".into(),
                    tone: TicketSubtextTone::Muted,
                    emphasized: false,
                },
            ]
        );

        let runbook = record.runbook_step_progress();
        let subtext = build_ticket_subtext_segments(
            &record,
            runbook.as_ref(),
            true,
            Some("ready-for-human"),
            2,
        );
        assert_eq!(
            subtext,
            vec![
                TicketSubtextSegment {
                    text: "Step 3/13 · Implement".into(),
                    tone: TicketSubtextTone::Accent,
                    emphasized: true,
                },
                TicketSubtextSegment {
                    text: "Deploy".into(),
                    tone: TicketSubtextTone::Accent,
                    emphasized: false,
                },
                TicketSubtextSegment {
                    text: "ready".into(),
                    tone: TicketSubtextTone::Ready,
                    emphasized: false,
                },
                TicketSubtextSegment {
                    text: "ready-for-human".into(),
                    tone: TicketSubtextTone::Attention,
                    emphasized: false,
                },
                TicketSubtextSegment {
                    text: "2 blocked".into(),
                    tone: TicketSubtextTone::Attention,
                    emphasized: false,
                },
            ]
        );

        record.labels = vec!["runbook:09-deploy".into(), "deploy".into()];
        let deploy_runbook = record.runbook_step_progress();
        let deduped =
            build_ticket_subtext_segments(&record, deploy_runbook.as_ref(), false, None, 0);
        assert_eq!(
            deduped,
            vec![TicketSubtextSegment {
                text: "Step 9/13 · Deploy".into(),
                tone: TicketSubtextTone::Accent,
                emphasized: true,
            }]
        );

        record.labels.clear();
        let empty = build_ticket_subtext_segments(&record, None, false, None, 0);
        assert!(empty.is_empty());
        Ok(())
    }

    #[test]
    fn ticket_row_and_subtext_click_routes_to_ticket_detail_with_runbook_breakdown()
    -> Result<(), owo_mux_core::CoreError> {
        use super::{
            TicketCardClickTarget, TicketDetailModalState, TicketUiSurface,
            ticket_card_click_target,
        };
        use owo_mux_core::{TicketRecord, project_runbook_progress_popover};

        assert_eq!(
            ticket_card_click_target(TicketUiSurface::DrawerRow),
            TicketCardClickTarget::OpenDetailModal
        );
        assert_eq!(
            ticket_card_click_target(TicketUiSurface::KanbanTile),
            TicketCardClickTarget::OpenDetailModal
        );

        let repo = RepoSlug::parse("OwO-Workshop/owo-mux")?;
        let record = TicketRecord {
            id: repo.ticket_id(219),
            repository: repo,
            number: 219,
            title: "Click subtext opens Ticket Detail".into(),
            url: "https://github.com/OwO-Workshop/owo-mux/issues/219".into(),
            body: "## Rollout\n- [x] 1. Plan\n- [x] 2. Workspace\n- [ ] 3. Implement\n".into(),
            labels: vec!["runbook:03-implement".into()],
            assignees: Vec::new(),
            is_open: true,
            parent_number: None,
            sub_issue_total: 0,
            sub_issue_completed: 0,
            open_blocker_count: 0,
            blocked_by_numbers: Vec::new(),
            updated_at: None,
            author: None,
            comment_count: 0,
        };

        let mut detail = TicketDetailModalState::default();
        detail.open(record.clone(), 100);
        let resolved = detail
            .resolve_record(std::slice::from_ref(&record))
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "detail record missing"))?;
        assert_eq!(resolved.number, 219);

        let breakdown = project_runbook_progress_popover(resolved).ok_or_else(|| {
            owo_mux_core::CoreError::backend("test", "missing inline runbook breakdown")
        })?;
        assert_eq!(breakdown.progress.pill_label(), "Step 3/3 · Implement");
        assert_eq!(breakdown.completed_count, 2);
        assert_eq!(breakdown.steps.len(), 3);
        Ok(())
    }

    #[test]
    fn no_capsule_pills_or_truncate_remain_in_audited_ui_sources() {
        let allowed_dot_or_thumb_tokens = [
            "TICKET_STATUS_DOT_PX",
            "FOLDER_STATUS_DOT_PX",
            "SIDEBAR_STATUS_RING_PX",
            "SIDEBAR_STATUS_CORE_PX",
            "SIDEBAR_BUDDY_STATUS_DOT_PX",
            "MONITOR_HOST_DOT_PX",
            "PALETTE_STATUS_DOT_PX",
            "DRAWER_TAB_INDICATOR_DOT_PX",
            "TOAST_DOT_SIZE_PX",
            "SETTINGS_THEME_SWATCH_DOT_PX",
            "SETTINGS_TOGGLE_KNOB_PX",
        ];
        let sources: [(&str, &str); 13] = [
            ("panels/ambient_sliver.rs", include_str!("ambient_sliver.rs")),
            (
                "panels/artifact_webview.rs",
                include_str!("artifact_webview.rs"),
            ),
            (
                "panels/buddies_sliver.rs",
                include_str!("buddies_sliver.rs"),
            ),
            (
                "panels/command_palette.rs",
                include_str!("command_palette.rs"),
            ),
            ("panels/mod.rs", include_str!("mod.rs")),
            (
                "panels/session_tracker.rs",
                include_str!("session_tracker.rs"),
            ),
            ("panels/sidebar.rs", include_str!("sidebar.rs")),
            ("panels/status_bar.rs", include_str!("status_bar.rs")),
            (
                "panels/system_monitor.rs",
                include_str!("system_monitor.rs"),
            ),
            ("panels/tickets.rs", include_str!("tickets.rs")),
            ("panels/toast_overlay.rs", include_str!("toast_overlay.rs")),
            ("settings_window.rs", include_str!("../settings_window.rs")),
            ("cockpit_shell.rs", include_str!("../cockpit_shell.rs")),
        ];

        let mut rounded_violations = Vec::new();
        let mut truncate_violations = Vec::new();
        for (path, source) in sources {
            let prod_source = source
                .split("\n#[cfg(test)]\nmod tests")
                .next()
                .unwrap_or(source);
            let lines: Vec<&str> = prod_source.lines().collect();
            for (index, line) in lines.iter().enumerate() {
                if line.contains(".rounded_full()") {
                    let start = index.saturating_sub(3);
                    let window = lines[start..=index].join("\n");
                    let allowed = allowed_dot_or_thumb_tokens
                        .iter()
                        .any(|token| window.contains(token));
                    if !allowed {
                        rounded_violations.push(format!("{path}:{}: {}", index + 1, line.trim()));
                    }
                }
                if line.contains(".truncate()") {
                    truncate_violations.push(format!("{path}:{}: {}", index + 1, line.trim()));
                }
            }
        }
        assert!(
            rounded_violations.is_empty(),
            "Found non-dot/non-thumb `.rounded_full()` capsule pills:\n{}",
            rounded_violations.join("\n")
        );
        assert!(
            truncate_violations.is_empty(),
            "Found GPUI `.truncate()` calls (use `.overflow_hidden().whitespace_nowrap()` instead):\n{}",
            truncate_violations.join("\n")
        );

        let tickets_prod = include_str!("tickets.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .unwrap_or("");
        assert!(
            !tickets_prod.contains("fn render_runbook_step_pill"),
            "tickets.rs must replace `render_runbook_step_pill` with inline clickable subtext"
        );
    }

    /// Slices the production body of `fn_signature` up to the next top-level `fn ` or doc comment block.
    fn extract_prod_function_body<'a>(
        prod_source: &'a str,
        fn_signature: &str,
    ) -> Result<&'a str, CoreError> {
        let start = prod_source.find(fn_signature).ok_or_else(|| {
            CoreError::backend(
                "test",
                format!("missing expected function `{fn_signature}` in tickets.rs"),
            )
        })?;
        let rest = &prod_source[start..];
        let end = rest[fn_signature.len()..]
            .find("\n/// ")
            .or_else(|| rest[fn_signature.len()..].find("\nfn "))
            .or_else(|| rest[fn_signature.len()..].find("\npub(crate) fn "))
            .map_or(rest.len(), |offset| fn_signature.len() + offset);
        Ok(&rest[..end])
    }

    #[test]
    fn ticket_subtext_row_uses_w_full_flex_shrink_0_and_whitespace_nowrap_without_bare_min_w_0()
    -> Result<(), CoreError> {
        use super::{TicketSubtextSegment, TicketSubtextTone, render_ticket_subtext_row};

        let tickets_prod = include_str!("tickets.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .unwrap_or("");
        let subtext_fn = extract_prod_function_body(tickets_prod, "fn render_ticket_subtext_row(")?;

        assert!(
            subtext_fn.contains(".w_full()")
                && subtext_fn.contains(".min_w_0()")
                && subtext_fn.contains(".flex_wrap()")
                && subtext_fn.contains(".gap_x_1()")
                && subtext_fn.contains(".gap_y_0p5()"),
            "render_ticket_subtext_row outer row must set .w_full().min_w_0().flex_wrap().gap_x_1().gap_y_0p5()"
        );
        assert!(
            subtext_fn.matches(".flex_shrink_0()").count() >= 2,
            "both separator and segment divs in render_ticket_subtext_row must set .flex_shrink_0()"
        );
        assert!(
            subtext_fn.matches(".whitespace_nowrap()").count() >= 2,
            "both separator and segment divs in render_ticket_subtext_row must set .whitespace_nowrap()"
        );
        assert!(
            subtext_fn.matches(".line_height(px(").count() >= 2,
            "both separator and segment divs in render_ticket_subtext_row must set explicit line_height"
        );
        assert!(
            subtext_fn.contains(".max_w_full()") && subtext_fn.contains(".overflow_hidden()"),
            "segment divs in render_ticket_subtext_row must bound long custom labels with .max_w_full().overflow_hidden()"
        );
        assert_eq!(
            subtext_fn.matches(".min_w_0()").count(),
            1,
            "only the outer row container in render_ticket_subtext_row may call .min_w_0(); never bare .min_w_0() on inline segments inside flex_wrap"
        );

        let segments = vec![
            TicketSubtextSegment {
                text: "#222".into(),
                tone: TicketSubtextTone::Muted,
                emphasized: true,
            },
            TicketSubtextSegment {
                text: "Step 8/13 · Sign-off".into(),
                tone: TicketSubtextTone::Accent,
                emphasized: true,
            },
            TicketSubtextSegment {
                text: "Deploy: staging".into(),
                tone: TicketSubtextTone::Accent,
                emphasized: false,
            },
        ];
        let _rendered = render_ticket_subtext_row(&segments, owo_mux_core::ThemeColors::default());
        Ok(())
    }

    #[test]
    fn ticket_rows_kanban_cards_and_board_tooltip_enforce_non_collapsing_layout_invariants()
    -> Result<(), CoreError> {
        let tickets_prod = include_str!("tickets.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .unwrap_or("");

        let drawer_row_fn = extract_prod_function_body(tickets_prod, "fn render_ticket_row(")?;
        assert!(
            drawer_row_fn.contains(".w_full()")
                && drawer_row_fn.contains(".flex_shrink_0()")
                && drawer_row_fn.contains(".line_height(px("),
            "render_ticket_row must set .w_full().flex_shrink_0() on the card and explicit line_height on the title"
        );

        let kanban_card_fn = extract_prod_function_body(tickets_prod, "fn render_kanban_ticket(")?;
        assert!(
            kanban_card_fn.contains(".w_full()")
                && kanban_card_fn.contains(".flex_shrink_0()")
                && kanban_card_fn.contains(".line_height(px("),
            "render_kanban_ticket must set .w_full().flex_shrink_0() on the card and explicit line_height on the title"
        );

        assert!(
            tickets_prod.contains("Open Tickets Kanban Board (⌘M)"),
            "Tickets drawer Board button tooltip must advertise (⌘M)"
        );
        assert!(
            !tickets_prod.contains("(⌘B)"),
            "Tickets drawer must not leave stale (⌘B) tooltip references"
        );

        let lines: Vec<&str> = tickets_prod.lines().collect();
        let mut bare_min_w_0_violations = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            if !line.contains(".min_w_0()") {
                continue;
            }
            let start = index.saturating_sub(4);
            let end = (index + 6).min(lines.len());
            let window = lines[start..end].join("\n");
            let safe = window.contains(".flex_1()")
                || window.contains(".w_full()")
                || (window.contains(".overflow_hidden()")
                    && window.contains(".whitespace_nowrap()"));
            if !safe {
                bare_min_w_0_violations.push(format!("tickets.rs:{}: {}", index + 1, line.trim()));
            }
        }
        assert!(
            bare_min_w_0_violations.is_empty(),
            "Found bare .min_w_0() without .flex_1(), .w_full(), or .overflow_hidden()+.whitespace_nowrap():\n{}",
            bare_min_w_0_violations.join("\n")
        );
        Ok(())
    }

    #[test]
    fn current_repo_without_linked_repo_keeps_tickets_kanban_and_sync_age_empty()
    -> Result<(), CoreError> {
        use owo_mux_core::{CockpitController, Host, TicketRecord};

        let controller = CockpitController::new(Host::local(HostId::new("local"), "Local"));
        let repo_a = RepoSlug::parse("owo-workshop/alpha")?;
        let repo_b = RepoSlug::parse("owo-workshop/beta")?;
        let mut config = TicketsConfig::default();
        config.watched_repos = vec![repo_a.clone(), repo_b.clone()];

        let make_record = |repo: &RepoSlug, number: u64, title: &str| TicketRecord {
            id: repo.ticket_id(number),
            repository: repo.clone(),
            number,
            title: title.into(),
            url: format!("https://github.com/{repo}/issues/{number}"),
            body: String::new(),
            labels: vec!["ready-for-agent".into()],
            assignees: Vec::new(),
            is_open: true,
            parent_number: None,
            sub_issue_total: 0,
            sub_issue_completed: 0,
            open_blocker_count: 0,
            blocked_by_numbers: Vec::new(),
            updated_at: None,
            author: None,
            comment_count: 0,
        };

        let mut state = TicketsPanelState::new(config, None);
        state.records = vec![
            make_record(&repo_a, 1, "Alpha ticket"),
            make_record(&repo_b, 2, "Beta ticket"),
        ];
        state.record_repo_synced(&repo_a, 10_000);
        state.record_repo_synced(&repo_b, 20_000);
        state.rebuild_grouped(&controller);

        assert_eq!(state.filter, TicketFilter::CurrentRepo);
        assert_eq!(state.current_repo, None);
        assert_eq!(state.effective_filter(), TicketFilter::CurrentRepo);
        assert_eq!(state.cached_grouped.total_count(), 0);
        assert_eq!(state.effective_last_synced_at_ms(), None);

        let columns = state.kanban_columns(&controller);
        assert_eq!(columns.total_count(), 0);
        assert!(columns.frontier.is_empty());
        assert!(columns.active.is_empty());
        assert!(columns.needs_human.is_empty());
        assert!(columns.blocked.is_empty());

        let expected_unlinked_empty = Some(super::TicketsEmptyStateCopy {
            heading: Some("No tickets"),
            body: "No repository linked to this session.".to_string(),
        });
        assert_eq!(
            super::tickets_empty_state_copy(TicketFilter::CurrentRepo, None, true, 0, false),
            expected_unlinked_empty
        );
        assert_eq!(
            super::tickets_empty_state_copy(TicketFilter::CurrentRepo, None, false, 0, false),
            expected_unlinked_empty
        );
        assert_eq!(
            super::tickets_empty_state_copy(
                TicketFilter::CurrentRepo,
                Some(&repo_a),
                true,
                0,
                false
            ),
            Some(super::TicketsEmptyStateCopy {
                heading: None,
                body: "Clean slate — no open GitHub Issues in alpha.".to_string(),
            })
        );
        assert_eq!(
            super::tickets_empty_state_copy(TicketFilter::AllWatchedRepos, None, false, 0, false),
            Some(super::TicketsEmptyStateCopy {
                heading: Some("No watched repositories yet"),
                body: "Open a GitHub repo Session or add watched_repos to ~/.config/owo/mux.toml."
                    .to_string(),
            })
        );

        let idle_status = super::project_panel_tickets_status_bar(&state, 2, 25_000);
        assert_eq!(idle_status.tone, owo_mux_core::TicketsStatusTone::Idle);
        assert_eq!(idle_status.label, "No repo linked");
        assert!(!idle_status.show_retry);

        state.sync_phase = TicketSyncPhase::DiscoveringRepos { target_count: 1 };
        let discovering_status = super::project_panel_tickets_status_bar(&state, 2, 25_000);
        assert_eq!(
            discovering_status.tone,
            owo_mux_core::TicketsStatusTone::Syncing
        );
        state.sync_phase = TicketSyncPhase::Idle;

        state.filter = TicketFilter::AllWatchedRepos;
        state.rebuild_grouped(&controller);
        assert_eq!(state.effective_filter(), TicketFilter::AllWatchedRepos);
        assert_eq!(state.cached_grouped.total_count(), 2);
        assert_eq!(state.effective_last_synced_at_ms(), Some(20_000));
        assert_eq!(state.kanban_columns(&controller).total_count(), 2);
        let all_status = super::project_panel_tickets_status_bar(&state, 2, 25_000);
        assert_eq!(all_status.tone, owo_mux_core::TicketsStatusTone::Healthy);
        assert!(all_status.label.contains("2 repos"));
        Ok(())
    }

    #[test]
    fn ticket_subagent_badge_uses_robot_icon_and_omits_zero_or_none()
    -> Result<(), owo_mux_core::CoreError> {
        assert_eq!(super::format_ticket_subagent_badge(None), None);
        assert_eq!(super::format_ticket_subagent_badge(Some(0)), None);
        assert_eq!(
            super::format_ticket_subagent_badge(Some(1)),
            Some("🤖 1".to_string())
        );
        assert_eq!(
            super::format_ticket_subagent_badge(Some(3)),
            Some("🤖 3".to_string())
        );
        let tickets_prod = include_str!("tickets.rs")
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .ok_or_else(|| owo_mux_core::CoreError::backend("test", "missing tickets source"))?;
        assert!(
            !tickets_prod.contains('⚡') && !tickets_prod.contains("\\u{26a1}"),
            "tickets panel must use robot icon rather than lightning bolt for subagents"
        );
        Ok(())
    }
}
