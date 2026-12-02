use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use code_buddy_core::{
    CockpitController, ContextUsageLevel, DispatchPlan, DispatchRequest, GroupedTicket,
    GroupedTickets, HostId, HostKind, KanbanBoardColumns, KanbanTicket, NEEDS_INFO_LABEL,
    NEEDS_TRIAGE_LABEL, READY_FOR_HUMAN_LABEL, RelativeSyncAgeBucket, RepoSlug, Session, SessionId,
    SessionStatus, TICKET_SPINNER_FRAME_DURATION_MS, ThemeColors, TicketFilter, TicketId,
    TicketRecord, TicketSource, TicketSyncPhase, TicketsConfig, TicketsStatusBarInput,
    TicketsStatusTone, group_tickets, is_safe_openable_url, merge_watched_repos,
    plan_worktree_dispatch, project_kanban_columns, project_tickets_status_bar,
    relative_sync_age_bucket,
};
use gpui::{
    Context, FontWeight, ImageSource, MouseButton, SharedString, Task, Window, div, img,
    prelude::*, px, rgb, rgba,
};

use crate::cockpit_shell::CockpitShell;
use crate::gh_tickets::GhTicketSource;
use crate::panels::buddies_sliver::resolve_buddy_sprite_source;
use crate::panels::{
    BuddiesSliverState, context_usage_color, simple_tooltip_builder, status_color,
};
use crate::theme;

/// Supported preset coding agent CLIs offered in the Enter-to-go Dispatch launcher.
const DISPATCH_AGENT_PRESETS: [&str; 4] = ["agy", "claude", "codex", "zsh"];

/// Diameter in logical pixels of section accent dots and linked-Session status indicators in the Tickets Panel (6 px balances `text_xs` headers).
const TICKET_STATUS_DOT_PX: f32 = 6.0;

/// Duration in milliseconds of the smooth zoom-in transition opening the Tickets Kanban board modal (`PROG-051`).
pub(crate) const KANBAN_OPEN_DURATION_MS: u64 = 200;

/// Duration in milliseconds of the smooth zoom-out transition closing the Tickets Kanban board modal (`PROG-051`).
pub(crate) const KANBAN_CLOSE_DURATION_MS: u64 = 160;

/// Maximum logical width in pixels of the centered Tickets Kanban board modal sheet (1280 px fits 4 balanced columns comfortably).
const KANBAN_MODAL_MAX_WIDTH_PX: f32 = 1280.0;

/// Maximum logical height in pixels of the centered Tickets Kanban board modal sheet.
const KANBAN_MODAL_MAX_HEIGHT_PX: f32 = 820.0;

/// Horizontal viewport margin in logical pixels around the centered Tickets Kanban board modal sheet.
const KANBAN_MODAL_EDGE_MARGIN_X_PX: f32 = 28.0;

/// Vertical viewport margin in logical pixels around the centered Tickets Kanban board modal sheet.
const KANBAN_MODAL_EDGE_MARGIN_Y_PX: f32 = 28.0;

/// Minimum preferred logical width in pixels for the Tickets Kanban board sheet before shrinking to narrow viewports.
const KANBAN_MODAL_MIN_WIDTH_PX: f32 = 320.0;

/// Minimum preferred logical height in pixels for the Tickets Kanban board sheet before shrinking to short viewports.
const KANBAN_MODAL_MIN_HEIGHT_PX: f32 = 240.0;

/// Absolute floor logical width in pixels when the viewport itself is narrower than `KANBAN_MODAL_MIN_WIDTH_PX`.
const KANBAN_MODAL_FLOOR_WIDTH_PX: f32 = 180.0;

/// Absolute floor logical height in pixels when the viewport itself is shorter than `KANBAN_MODAL_MIN_HEIGHT_PX`.
const KANBAN_MODAL_FLOOR_HEIGHT_PX: f32 = 160.0;

/// Fallback anchor margin in logical pixels from the right edge when opening the Kanban board while the Right Drawer is closed.
const KANBAN_ANCHOR_FALLBACK_RIGHT_MARGIN_PX: f32 = 16.0;

/// Fallback anchor height in logical pixels when opening the Kanban board while the Right Drawer is closed.
const KANBAN_ANCHOR_FALLBACK_HEIGHT_PX: f32 = 220.0;

/// Minimum logical width in pixels for each Kanban column so cards stay readable and scroll horizontally on narrow windows.
const KANBAN_COLUMN_MIN_WIDTH_PX: f32 = 248.0;

/// Logical pixel size of live Buddy sprites rendered on linked Session cards inside the Tickets Kanban board.
const KANBAN_CARD_BUDDY_SPRITE_PX: f32 = 24.0;

/// Maximum backdrop scrim alpha byte (`0x80` ≈ 50% opacity black) reached when the Tickets Kanban board is fully open.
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
    let inv = 1.0 - clamped;
    1.0 - inv * inv * inv
}

/// Pure lifecycle state machine driving the smooth zoom-in / zoom-out Tickets Kanban modal with zero idle CPU (`#69`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) enum KanbanModalState {
    /// Board is completely closed; native `WKWebView`s are unoccluded and zero animation frames are scheduled.
    #[default]
    Closed,
    /// Board is actively zooming out from the Tickets drawer anchor rect to the centered full-window rect.
    Opening {
        /// Monotonic millisecond timestamp when the opening segment started.
        started_at_ms: u64,
        /// Captured visual progress (`0.0..=1.0`) at transition start for seamless mid-flight reversals.
        start_progress: f32,
    },
    /// Board is fully open at rest; native `WKWebView`s remain occluded and zero animation frames are scheduled.
    Open,
    /// Board is actively zooming back down toward the Tickets drawer anchor rect; native `WKWebView`s stay occluded until `Closed`.
    Closing {
        /// Monotonic millisecond timestamp when the closing segment started.
        started_at_ms: u64,
        /// Captured visual progress (`0.0..=1.0`) at transition start for seamless mid-flight reversals.
        start_progress: f32,
    },
}

impl KanbanModalState {
    /// Returns `true` across `Opening | Open | Closing` when the modal overlay is rendered and `WKWebView`s must stay occluded.
    pub(crate) const fn is_visible(&self) -> bool {
        !matches!(self, Self::Closed)
    }

    /// Returns `true` strictly while `Opening` or `Closing` so `window.request_animation_frame()` never runs at rest (`#69`).
    pub(crate) const fn is_animating(&self) -> bool {
        matches!(self, Self::Opening { .. } | Self::Closing { .. })
    }

    /// Returns `true` while the board is `Opening` or `Open` and should accept user actions rather than dismissing.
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
                let start = if start_progress.is_finite() {
                    start_progress.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let remaining = (1.0 - start).clamp(0.0, 1.0);
                if remaining <= 0.0 {
                    return 1.0;
                }
                let effective_duration_ms = ((KANBAN_OPEN_DURATION_MS as f32) * remaining).max(1.0);
                let elapsed_ms = now_ms.saturating_sub(started_at_ms) as f32;
                let raw_t = (elapsed_ms / effective_duration_ms).clamp(0.0, 1.0);
                (start + remaining * ease_out_cubic(raw_t)).clamp(0.0, 1.0)
            }
            Self::Closing {
                started_at_ms,
                start_progress,
            } => {
                let start = if start_progress.is_finite() {
                    start_progress.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                if start <= 0.0 {
                    return 0.0;
                }
                let effective_duration_ms = ((KANBAN_CLOSE_DURATION_MS as f32) * start).max(1.0);
                let elapsed_ms = now_ms.saturating_sub(started_at_ms) as f32;
                let raw_t = (elapsed_ms / effective_duration_ms).clamp(0.0, 1.0);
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
                let start = if start_progress.is_finite() {
                    start_progress.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let remaining = (1.0 - start).clamp(0.0, 1.0);
                let effective_duration_ms = ((KANBAN_OPEN_DURATION_MS as f32) * remaining).max(1.0);
                if remaining <= 0.0
                    || (now_ms.saturating_sub(started_at_ms) as f32) >= effective_duration_ms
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
                let start = if start_progress.is_finite() {
                    start_progress.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let effective_duration_ms = ((KANBAN_CLOSE_DURATION_MS as f32) * start).max(1.0);
                if start <= 0.0
                    || (now_ms.saturating_sub(started_at_ms) as f32) >= effective_duration_ms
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

/// Logical pixel rectangle describing the animated Tickets Kanban modal sheet bounds inside the window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct KanbanSheetRect {
    /// Horizontal offset from the window's left edge in logical pixels.
    pub(crate) left_px: f32,
    /// Vertical offset from the window's top edge in logical pixels.
    pub(crate) top_px: f32,
    /// Sheet width in logical pixels.
    pub(crate) width_px: f32,
    /// Sheet height in logical pixels.
    pub(crate) height_px: f32,
}

impl KanbanSheetRect {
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

/// Computes the centered full-window target rectangle for the Tickets Kanban board, clamped safely for narrow viewports.
pub(crate) fn compute_kanban_target_rect(
    viewport_width_px: f32,
    viewport_height_px: f32,
) -> KanbanSheetRect {
    let vw = sanitize_viewport_dimension(viewport_width_px, theme::DEFAULT_WINDOW_WIDTH_PX);
    let vh = sanitize_viewport_dimension(viewport_height_px, theme::DEFAULT_WINDOW_HEIGHT_PX);

    let available_w = (vw - 2.0 * KANBAN_MODAL_EDGE_MARGIN_X_PX).max(0.0);
    let width_px = if available_w < KANBAN_MODAL_MIN_WIDTH_PX {
        available_w.max(KANBAN_MODAL_FLOOR_WIDTH_PX).min(vw)
    } else {
        available_w.clamp(KANBAN_MODAL_MIN_WIDTH_PX, KANBAN_MODAL_MAX_WIDTH_PX)
    };

    let available_h = (vh - 2.0 * KANBAN_MODAL_EDGE_MARGIN_Y_PX).max(0.0);
    let height_px = if available_h < KANBAN_MODAL_MIN_HEIGHT_PX {
        available_h.max(KANBAN_MODAL_FLOOR_HEIGHT_PX).min(vh)
    } else {
        available_h.clamp(KANBAN_MODAL_MIN_HEIGHT_PX, KANBAN_MODAL_MAX_HEIGHT_PX)
    };

    let left_px = ((vw - width_px) * 0.5).max(0.0);
    let top_px = ((vh - height_px) * 0.5).max(0.0);
    KanbanSheetRect {
        left_px,
        top_px,
        width_px,
        height_px,
    }
}

/// Computes the starting/ending zoom anchor rectangle aligned to the Right Drawer Tickets region (or right-edge fallback when closed).
pub(crate) fn compute_kanban_anchor_rect(
    viewport_width_px: f32,
    viewport_height_px: f32,
    right_drawer_width_px: Option<f32>,
) -> KanbanSheetRect {
    let vw = sanitize_viewport_dimension(viewport_width_px, theme::DEFAULT_WINDOW_WIDTH_PX);
    let vh = sanitize_viewport_dimension(viewport_height_px, theme::DEFAULT_WINDOW_HEIGHT_PX);
    let top_px = theme::PANEL_HEADER_HEIGHT_PX.min((vh * 0.25).max(0.0));

    match right_drawer_width_px.filter(|w| w.is_finite() && *w > 0.0) {
        Some(drawer_width) => {
            let width_px = drawer_width.min(vw).max(1.0);
            let left_px = (vw - width_px).max(0.0);
            let height_px = (vh - top_px).max(1.0);
            KanbanSheetRect {
                left_px,
                top_px,
                width_px,
                height_px,
            }
        }
        None => {
            let width_px = theme::TICKETS_PANEL_WIDTH_PX.min((vw * 0.45).max(1.0));
            let left_px = (vw - width_px - KANBAN_ANCHOR_FALLBACK_RIGHT_MARGIN_PX).max(0.0);
            let height_px = KANBAN_ANCHOR_FALLBACK_HEIGHT_PX.min((vh - top_px).max(1.0));
            KanbanSheetRect {
                left_px,
                top_px,
                width_px,
                height_px,
            }
        }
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

/// Viewport and anchor metrics passed into `render_tickets_kanban_modal`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct KanbanModalViewport {
    /// Active GPUI window viewport width in logical pixels.
    pub(crate) width_px: f32,
    /// Active GPUI window viewport height in logical pixels.
    pub(crate) height_px: f32,
    /// Current logical width in pixels of the open Right Drawer, or `None` when collapsed.
    pub(crate) right_drawer_width_px: Option<f32>,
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
    /// Builds a launcher state with a precomputed `DispatchPlan` preview.
    pub(crate) fn new(
        ticket: TicketRecord,
        selected_host_id: HostId,
        selected_agent: String,
        repo_root: Option<String>,
    ) -> Self {
        let cached_preview = compute_preview(
            &ticket,
            &selected_host_id,
            &selected_agent,
            repo_root.as_deref(),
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
    pub(crate) fn recompute_preview(&mut self) {
        self.cached_preview = compute_preview(
            &self.ticket,
            &self.selected_host_id,
            &self.selected_agent,
            self.repo_root.as_deref(),
        );
    }
}

/// Computes a `DispatchPlan` preview for the launcher, returning an actionable config error if `repo_root` is missing.
fn compute_preview(
    ticket: &TicketRecord,
    host_id: &HostId,
    agent_command: &str,
    repo_root: Option<&str>,
) -> Result<DispatchPlan, String> {
    let Some(repo_root) = repo_root else {
        return Err(format!(
            "No checkout path known for {} on {}. Add it under [repos] in ~/.config/code-buddy/config.toml.",
            ticket.repository, host_id
        ));
    };
    plan_worktree_dispatch(&DispatchRequest {
        ticket: ticket.clone(),
        repo_root: repo_root.to_string(),
        host_id: host_id.clone(),
        agent_command: agent_command.to_string(),
    })
    .map_err(|err| err.to_string())
}

/// UI and background-sync state for the collapsible right-hand Tickets Panel.
pub(crate) struct TicketsPanelState {
    /// Ticket tracker adapter (`GhTicketSource` in production) used for background issue fetches and claims.
    pub source: Arc<dyn TicketSource>,
    /// Parsed `[tickets]` and `[repos]` configuration from `~/.config/code-buddy/config.toml`.
    pub config: TicketsConfig,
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
    /// Persistent error from parsing `~/.config/code-buddy/config.toml` (never wiped by refresh).
    pub config_error: Option<String>,
    /// Transient error from `gh` sync or claim operations.
    pub status_error: Option<String>,
    /// Open Enter-to-go Dispatch confirmation launcher, if the user clicked a Frontier Ticket.
    pub dispatch_launcher: Option<DispatchLauncherState>,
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
            filter: TicketFilter::AllWatchedRepos,
            records: Vec::new(),
            cached_grouped: GroupedTickets::default(),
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
            dispatch_launcher: None,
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

    /// Records a successful fetch for `repo` at monotonic timestamp `now_ms`, updating per-repo and aggregate freshness.
    pub(crate) fn record_repo_synced(&mut self, repo: &RepoSlug, now_ms: u64) {
        self.fetched_repos.insert(repo.clone());
        self.repo_last_synced_ms.insert(repo.clone(), now_ms);
        self.last_synced_at_ms = Some(now_ms);
        if self.filter != TicketFilter::CurrentRepo || self.current_repo.as_ref() == Some(repo) {
            self.last_status_age_bucket = Some(RelativeSyncAgeBucket::JustNow);
        }
    }

    /// Returns the effective last-synced monotonic timestamp for the active scope (`CurrentRepo` uses that repo's timestamp).
    pub(crate) fn effective_last_synced_at_ms(&self) -> Option<u64> {
        if self.filter == TicketFilter::CurrentRepo
            && let Some(repo) = &self.current_repo
        {
            return self.repo_last_synced_ms.get(repo).copied();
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
    /// Remote SSH Hosts strictly require `[repos]` config so local MacBook paths are never sent over SSH.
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

    /// Rebuilds the cached Frontier / Active / Blocked sections so 120 Hz renders stay allocation-free.
    pub(crate) fn rebuild_grouped(&mut self, controller: &CockpitController) {
        let linked = controller.linked_sessions_by_ticket();
        self.cached_grouped = group_tickets(
            &self.records,
            &linked,
            self.filter,
            self.current_repo.as_ref(),
        );
    }

    /// Opens the pre-filled Dispatch launcher for `ticket` using `config.toml` defaults,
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
        self.dispatch_launcher = Some(DispatchLauncherState::new(
            ticket,
            selected_host_id,
            self.config.default_agent.clone(),
            repo_root,
        ));
    }

    /// Advances the dispatch generation counter and drops any in-flight dispatch task.
    pub(crate) fn cancel_dispatch(&mut self) {
        self.dispatch_generation = self.dispatch_generation.wrapping_add(1);
        self.dispatch_launcher = None;
        self.dispatch_task = None;
    }
}

/// Renders the Tickets tab body (filter bar, Sync button, scrollable Frontier / Active / Blocked sections,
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
    let show_repo_badge = state.filter != TicketFilter::CurrentRepo || watched_repos.len() > 1;

    let current_repo_label = state.current_repo.as_ref().map_or_else(
        || "Current Repo".to_string(),
        |slug| slug.name().to_string(),
    );

    let mut content = div()
        .id("tickets-panel-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p_2p5()
        .flex()
        .flex_col()
        .gap_3();

    if let Some(launcher) = &state.dispatch_launcher {
        content = content.child(render_dispatch_launcher(
            controller, launcher, "drawer", colors, cx,
        ));
    }

    if let Some(config_err) = &state.config_error {
        content = content.child(render_error_banner(config_err, colors));
    }

    if let Some(status_err) = &state.status_error {
        content = content.child(render_error_banner(status_err, colors));
    }

    if watched_repos.is_empty() && !state.loading {
        content = content.child(
            div()
                .p_3()
                .rounded_md()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child("No watched repositories yet"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .child("Open a GitHub repo Session or add watched_repos to ~/.config/code-buddy/config.toml."),
                ),
        );
    } else if grouped.total_count() == 0 && !state.loading {
        let empty_hint = if state.filter == TicketFilter::CurrentRepo
            && state.current_repo.is_none()
        {
            "No git repo detected for the active Session. Switch to All Repos to view watched repositories."
        } else {
            "Clean slate — no open GitHub Issues match this filter."
        };
        content = content.child(
            div()
                .p_3()
                .rounded_md()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .text_xs()
                .text_color(rgb(colors.text_secondary))
                .child(empty_hint),
        );
    } else {
        content = content
            .child(render_section(
                SectionDisplay {
                    title: "FRONTIER",
                    accent_color: colors.status_running,
                    show_repo_badge,
                    kind: SectionKind::Frontier,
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
                .flex_shrink_0()
                .px_2p5()
                .py_2()
                .flex()
                .items_center()
                .gap_1p5()
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .child(render_filter_pill(
                    colors,
                    "tickets-filter-current",
                    &current_repo_label,
                    state.filter == TicketFilter::CurrentRepo,
                    TicketFilter::CurrentRepo,
                    cx,
                ))
                .child(render_filter_pill(
                    colors,
                    "tickets-filter-all",
                    &format!("All ({})", watched_repos.len()),
                    state.filter == TicketFilter::AllWatchedRepos,
                    TicketFilter::AllWatchedRepos,
                    cx,
                ))
                .child(
                    div()
                        .id("tickets-refresh-button")
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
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
                )
                .child(
                    div()
                        .id("tickets-kanban-expand-button")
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
                        .tooltip(simple_tooltip_builder(
                            "Open Tickets Kanban Board (⌘⇧K)",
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
                ),
        )
        .child(content)
        .child(render_tickets_status_bar(
            state,
            watched_repos.len(),
            now_ms,
            colors,
            cx,
        ))
}

/// Renders the compact pinned bottom footer showing live sync phase/spinner, coarse relative age + scope, or classified error + `Retry`.
fn render_tickets_status_bar(
    state: &TicketsPanelState,
    watched_repo_count: usize,
    now_ms: u64,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let status = project_tickets_status_bar(&TicketsStatusBarInput {
        phase: &state.sync_phase,
        last_synced_at_ms: state.effective_last_synced_at_ms(),
        now_ms,
        status_error: state.status_error.as_deref(),
        filter: state.filter,
        current_repo: state.current_repo.as_ref(),
        watched_repo_count,
    });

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

    div()
        .id("tickets-status-bar")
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
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1p5()
                .child(indicator)
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(text_color))
                        .truncate()
                        .child(status.label),
                ),
        )
        .when(status.show_retry, |el| {
            el.child(
                div()
                    .id("tickets-status-retry-button")
                    .flex_shrink_0()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(colors.bg_surface))
                    .border_1()
                    .border_color(rgb(colors.status_error))
                    .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(colors.status_error))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|shell, _, _window, cx| {
                            cx.stop_propagation();
                            shell.refresh_tickets(cx);
                        }),
                    )
                    .child("Retry"),
            )
        })
}

/// Renders a bordered error banner inside the Tickets Panel for config or `gh` sync errors.
fn render_error_banner(message: &str, colors: ThemeColors) -> impl IntoElement {
    div()
        .p_2()
        .rounded_md()
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(rgb(colors.status_error))
        .text_xs()
        .text_color(rgb(colors.status_error))
        .child(message.to_string())
}

/// Renders a clickable filter pill (`Current Repo` or `All (N)`) that switches `CockpitShell`'s ticket scope.
fn render_filter_pill(
    colors: ThemeColors,
    id: &'static str,
    label: &str,
    selected: bool,
    target_filter: TicketFilter,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_1()
        .px_2()
        .py_1()
        .rounded_md()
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
            rgb(colors.bg_surface)
        })
        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
        .text_xs()
        .text_color(if selected {
            rgb(colors.text_primary)
        } else {
            rgb(colors.text_secondary)
        })
        .truncate()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, _window, cx| {
                shell.set_ticket_filter(target_filter, cx);
            }),
        )
        .child(label.to_string())
}

/// Ticket grouping bucket rendered in the Tickets Panel, controlling row click behavior and badges.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SectionKind {
    /// Unblocked, unassigned Tickets that open the Enter-to-go Dispatch launcher on click.
    Frontier,
    /// Tickets linked to a live Session that focus that Session on click.
    Active,
    /// Tickets waiting on open blockers, rendered dimmed and non-dispatchable.
    Blocked,
}

/// Visual configuration passed into `render_section` for one Tickets Panel bucket.
struct SectionDisplay<'a> {
    /// Section heading text displayed above the ticket rows.
    title: &'a str,
    /// RGB hex accent color for the leading section dot.
    accent_color: u32,
    /// Whether each row should display its `owner/repo` badge (enabled in `AllWatchedRepos` mode).
    show_repo_badge: bool,
    /// Grouping bucket controlling row affordances and dimming.
    kind: SectionKind,
    /// Active theme palette for borders, surfaces, and text.
    colors: ThemeColors,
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
        colors,
    } = display;
    let mut section = div().flex().flex_col().gap_1p5().child(
        div()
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
                            .size(px(TICKET_STATUS_DOT_PX))
                            .rounded_full()
                            .bg(rgb(accent_color)),
                    )
                    .child(
                        div()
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
            colors,
            cx,
        ));
    }

    section
}

/// Renders one Ticket card with issue number, badges, title, and click action (focus linked Session or open Dispatch launcher).
fn render_ticket_row(
    ticket: &GroupedTicket,
    controller: &CockpitController,
    show_repo_badge: bool,
    kind: SectionKind,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let record = &ticket.record;
    let ticket_id: TicketId = record.id.clone();
    let linked_session = ticket
        .linked_session_id
        .and_then(|session_id| controller.session(session_id));

    let mut meta_row = div().flex().items_center().flex_wrap().gap_1().child(
        div()
            .text_xs()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(rgb(colors.text_muted))
            .child(format!("#{}", record.number)),
    );

    if show_repo_badge {
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(colors.bg_panel))
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child(record.repository.name().to_string()),
        );
    }

    if record.is_ready_for_agent() && kind == SectionKind::Frontier {
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(colors.bg_surface_active))
                .text_xs()
                .text_color(rgb(colors.status_running))
                .child("ready"),
        );
    }

    if record.sub_issue_total > 0 {
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(colors.bg_panel))
                .text_xs()
                .text_color(rgb(colors.text_secondary))
                .child(format!(
                    "{}/{} sub",
                    record.sub_issue_completed, record.sub_issue_total
                )),
        );
    }

    if let Some(parent) = record.parent_number {
        meta_row = meta_row.child(
            div()
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child(format!("↳ #{parent}")),
        );
    }

    if kind == SectionKind::Blocked {
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(colors.bg_panel))
                .text_xs()
                .text_color(rgb(colors.status_attention))
                .child(format!("{} blocked", ticket.active_blocker_count)),
        );
    }

    let mut row = div()
        .id(SharedString::from(format!(
            "ticket-row-{}",
            ticket_id.as_str()
        )))
        .p_2()
        .rounded_md()
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(if kind == SectionKind::Active {
            rgb(colors.border_accent)
        } else {
            rgb(colors.border_subtle)
        })
        .flex()
        .flex_col()
        .gap_1()
        .child(meta_row)
        .child(
            div()
                .text_xs()
                .text_color(rgb(colors.text_primary))
                .child(record.title.clone()),
        );

    if let Some(session) = linked_session {
        let focus_ticket_id = ticket_id.clone();
        row = row
            .cursor_pointer()
            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, _, window, cx| {
                    shell.focus_ticket_by_id(&focus_ticket_id, window, cx);
                }),
            )
            .child(
                div()
                    .pt_0p5()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .size(px(TICKET_STATUS_DOT_PX))
                            .rounded_full()
                            .bg(rgb(status_color(session.status, colors))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(colors.text_secondary))
                            .truncate()
                            .child(format!("Focus {}", session.title)),
                    ),
            );
    } else if kind == SectionKind::Frontier {
        let dispatch_record = record.clone();
        row = row.child(
            div().pt_0p5().flex().justify_end().child(
                div()
                    .id(SharedString::from(format!(
                        "dispatch-ticket-{}",
                        ticket_id.as_str()
                    )))
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(colors.accent_primary))
                    .hover(|style| style.bg(rgb(colors.accent_primary_hover)))
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(colors.text_primary))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |shell, _, window, cx| {
                            cx.stop_propagation();
                            shell.open_dispatch_launcher(dispatch_record.clone(), window, cx);
                        }),
                    )
                    .child("Dispatch"),
            ),
        );
    }

    row
}

/// Renders a selectable pill button inside the Dispatch launcher for choosing a target Host or agent CLI.
fn render_selector_pill(
    colors: ThemeColors,
    id: String,
    label: String,
    selected: bool,
    on_click: impl Fn(
        &mut CockpitShell,
        &gpui::MouseDownEvent,
        &mut gpui::Window,
        &mut Context<CockpitShell>,
    ) + 'static,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    div()
        .id(SharedString::from(id))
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
        .text_xs()
        .text_color(rgb(colors.text_primary))
        .on_mouse_down(MouseButton::Left, cx.listener(on_click))
        .child(label)
}

/// Renders the inline Enter-to-go Dispatch launcher displaying Host/agent pills, branch/worktree preview, and Launch/Cancel controls.
fn render_dispatch_launcher(
    controller: &CockpitController,
    launcher: &DispatchLauncherState,
    id_prefix: &'static str,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let mut host_row = div().flex().items_center().flex_wrap().gap_1();
    for host in controller.hosts() {
        let host_id = host.id.clone();
        let label = host.id.as_str().to_string();
        let selected = launcher.selected_host_id == host_id;
        host_row = host_row.child(render_selector_pill(
            colors,
            format!("{id_prefix}-dispatch-host-{label}"),
            label,
            selected,
            move |shell, _, _window, cx| {
                shell.select_dispatch_host(host_id.clone(), cx);
            },
            cx,
        ));
    }

    let mut agent_options: Vec<String> = DISPATCH_AGENT_PRESETS
        .iter()
        .map(|preset| (*preset).to_string())
        .collect();
    if !agent_options
        .iter()
        .any(|candidate| candidate == &launcher.selected_agent)
    {
        agent_options.push(launcher.selected_agent.clone());
    }

    let mut agent_row = div().flex().items_center().flex_wrap().gap_1();
    for agent in agent_options {
        let selected = launcher.selected_agent == agent;
        let agent_for_click = agent.clone();
        agent_row = agent_row.child(render_selector_pill(
            colors,
            format!("{id_prefix}-dispatch-agent-{agent}"),
            agent,
            selected,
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
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child(format!("Dispatch #{}", launcher.ticket.number)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child("↵ Go · Esc"),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(colors.text_secondary))
                .child(launcher.ticket.title.clone()),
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
                    .p_1p5()
                    .rounded_sm()
                    .bg(rgb(colors.bg_panel))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(colors.text_secondary))
                            .truncate()
                            .child(format!("Branch: {}", plan.branch_name)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(colors.text_muted))
                            .truncate()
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
    /// Placeholder text rendered when the column contains zero cards.
    empty_copy: &'static str,
    /// Accent RGB hex color for the leading column indicator dot.
    accent_color: u32,
    /// Whether cards in this column may open the inline Dispatch launcher when unlinked.
    allow_dispatch: bool,
    /// Whether each card should display its repository badge.
    show_repo_badge: bool,
    /// Active cockpit theme colors.
    colors: ThemeColors,
    /// Pre-resolved live Buddy sprites keyed by `SessionId`.
    buddy_sprites: &'a HashMap<SessionId, ImageSource>,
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

/// Renders the smooth zooming 4-column Tickets Kanban board modal overlay with shared scope/sync controls,
/// live Buddy sprites and session telemetry, inline Dispatch launcher reuse, and safe `GitHub ↗` links.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_tickets_kanban_modal(
    controller: &CockpitController,
    state: &TicketsPanelState,
    buddies_state: &mut BuddiesSliverState,
    modal_state: KanbanModalState,
    viewport: KanbanModalViewport,
    now_ms: u64,
    colors: ThemeColors,
    window: &mut Window,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement + use<> {
    let progress = modal_state.visual_progress(now_ms);
    let anchor = compute_kanban_anchor_rect(
        viewport.width_px,
        viewport.height_px,
        viewport.right_drawer_width_px,
    );
    let target = compute_kanban_target_rect(viewport.width_px, viewport.height_px);
    let rect = KanbanSheetRect::lerp(anchor, target, progress);
    let sheet_opacity =
        (KANBAN_SHEET_MIN_OPACITY + (1.0 - KANBAN_SHEET_MIN_OPACITY) * progress).clamp(0.0, 1.0);
    let backdrop_rgba = kanban_backdrop_rgba(progress);

    let linked_sessions = controller.linked_sessions_by_ticket();
    let session_statuses: HashMap<SessionId, SessionStatus> = controller
        .sessions()
        .iter()
        .map(|session| (session.id, session.status))
        .collect();
    let columns: KanbanBoardColumns = project_kanban_columns(
        &state.records,
        &linked_sessions,
        &session_statuses,
        state.filter,
        state.current_repo.as_ref(),
    );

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
    let show_repo_badge = state.filter != TicketFilter::CurrentRepo || watched_repos.len() > 1;
    let current_repo_label = state.current_repo.as_ref().map_or_else(
        || "Current Repo".to_string(),
        |slug| slug.name().to_string(),
    );
    let sync_status = project_tickets_status_bar(&TicketsStatusBarInput {
        phase: &state.sync_phase,
        last_synced_at_ms: state.effective_last_synced_at_ms(),
        now_ms,
        status_error: state.status_error.as_deref(),
        filter: state.filter,
        current_repo: state.current_repo.as_ref(),
        watched_repo_count: watched_repos.len(),
    });
    let sync_dot_color = match sync_status.tone {
        TicketsStatusTone::Syncing => colors.border_accent,
        TicketsStatusTone::Healthy => colors.status_running,
        TicketsStatusTone::Idle => colors.status_stopped,
        TicketsStatusTone::Error(_) => colors.status_error,
    };
    let sync_text_color = match sync_status.tone {
        TicketsStatusTone::Error(_) => colors.status_error,
        TicketsStatusTone::Syncing => colors.text_secondary,
        TicketsStatusTone::Healthy | TicketsStatusTone::Idle => colors.text_muted,
    };
    let sync_indicator = if let Some(spinner) = sync_status.spinner_glyph {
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
            .bg(rgb(sync_dot_color))
            .into_any_element()
    };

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
                .flex()
                .items_center()
                .gap_2()
                .min_w_0()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child("Tickets Board"),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded_full()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(format!("{}", columns.total_count())),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(render_kanban_scope_pill(
                            "kanban-filter-current",
                            &current_repo_label,
                            state.filter == TicketFilter::CurrentRepo,
                            TicketFilter::CurrentRepo,
                            colors,
                            cx,
                        ))
                        .child(render_kanban_scope_pill(
                            "kanban-filter-all",
                            &format!("All ({})", watched_repos.len()),
                            state.filter != TicketFilter::CurrentRepo,
                            TicketFilter::AllWatchedRepos,
                            colors,
                            cx,
                        )),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(colors.bg_surface))
                        .border_1()
                        .border_color(rgb(colors.border_subtle))
                        .child(sync_indicator)
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(sync_text_color))
                                .child(sync_status.label),
                        )
                        .when(sync_status.show_retry, |el| {
                            el.child(
                                div()
                                    .id("kanban-status-retry-button")
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .bg(rgb(colors.bg_panel))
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
                                    .child("Retry"),
                            )
                        }),
                )
                .child(
                    div()
                        .id("kanban-refresh-button")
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
                )
                .child(
                    div()
                        .id("kanban-close-button")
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

    let mut top_banners = div().flex_shrink_0().flex().flex_col().gap_2();
    let mut has_top_banners = false;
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
            controller, launcher, "kanban", colors, cx,
        ));
        has_top_banners = true;
    }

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
                allow_dispatch: true,
                show_repo_badge,
                colors,
                buddy_sprites: &buddy_sprites,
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
                allow_dispatch: false,
                show_repo_badge,
                colors,
                buddy_sprites: &buddy_sprites,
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
                allow_dispatch: true,
                show_repo_badge,
                colors,
                buddy_sprites: &buddy_sprites,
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
                allow_dispatch: false,
                show_repo_badge,
                colors,
                buddy_sprites: &buddy_sprites,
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
        .when(has_top_banners, |el| {
            el.child(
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

/// Renders a compact scope selector pill (`Current Repo` / `All (N)`) inside the Kanban board header.
fn render_kanban_scope_pill(
    id: &'static str,
    label: &str,
    selected: bool,
    target_filter: TicketFilter,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_shrink_0()
        .px_2()
        .py_1()
        .rounded_md()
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
            rgb(colors.bg_surface)
        })
        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
        .text_xs()
        .font_weight(if selected {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(if selected {
            rgb(colors.text_primary)
        } else {
            rgb(colors.text_secondary)
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, _window, cx| {
                cx.stop_propagation();
                shell.set_ticket_filter(target_filter, cx);
            }),
        )
        .child(label.to_string())
}

/// Renders one scrollable Kanban column container with header dot, title, count pill, and stacked cards.
fn render_kanban_column(
    display: KanbanColumnDisplay<'_>,
    cards: &[KanbanTicket],
    controller: &CockpitController,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let colors = display.colors;
    let mut body = div()
        .id(display.scroll_id)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p_2()
        .flex()
        .flex_col()
        .gap_2();

    if cards.is_empty() {
        body = body.child(
            div()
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
        for card in cards {
            let linked_session = card
                .grouped
                .linked_session_id
                .and_then(|session_id| controller.session(session_id));
            let sprite = card
                .grouped
                .linked_session_id
                .and_then(|session_id| display.buddy_sprites.get(&session_id))
                .cloned();
            body = body.child(render_kanban_card(
                card,
                linked_session,
                sprite,
                display.allow_dispatch,
                display.show_repo_badge,
                colors,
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
                                .size(px(TICKET_STATUS_DOT_PX))
                                .rounded_full()
                                .bg(rgb(display.accent_color)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_secondary))
                                .child(display.title),
                        ),
                )
                .child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_full()
                        .bg(rgb(colors.bg_surface))
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child(format!("{}", cards.len())),
                ),
        )
        .child(body)
}

/// Renders one rich Kanban Ticket card with metadata badges, live linked-Session Buddy/telemetry row,
/// upstream `#n` blocker chips, and `Focus` / `Dispatch` / safe `GitHub ↗` action buttons.
fn render_kanban_card(
    card: &KanbanTicket,
    linked_session: Option<&Session>,
    buddy_sprite: Option<ImageSource>,
    allow_dispatch: bool,
    show_repo_badge: bool,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let record = &card.grouped.record;
    let ticket_id = record.id.clone();

    let mut meta_row = div().flex().items_center().flex_wrap().gap_1().child(
        div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(colors.text_muted))
            .child(format!("#{}", record.number)),
    );

    if show_repo_badge {
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(colors.bg_panel))
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child(record.repository.name().to_string()),
        );
    }

    if record.is_ready_for_agent()
        && linked_session.is_none()
        && card.grouped.active_blocker_count == 0
    {
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(colors.bg_surface_active))
                .text_xs()
                .text_color(rgb(colors.status_running))
                .child("ready"),
        );
    }

    if let Some(triage_label) = human_triage_badge_label(record)
        && linked_session.is_none()
    {
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(colors.bg_panel))
                .text_xs()
                .text_color(rgb(colors.status_attention))
                .child(triage_label),
        );
    }

    if record.sub_issue_total > 0 {
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(colors.bg_panel))
                .text_xs()
                .text_color(rgb(colors.text_secondary))
                .child(format!(
                    "{}/{} sub",
                    record.sub_issue_completed, record.sub_issue_total
                )),
        );
    }

    if let Some(parent) = record.parent_number {
        meta_row = meta_row.child(
            div()
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child(format!("↳ #{parent}")),
        );
    }

    let card_border = match linked_session.map(|session| session.status) {
        Some(SessionStatus::NeedsAttention) => colors.status_attention,
        Some(SessionStatus::Error) => colors.status_error,
        Some(SessionStatus::Running | SessionStatus::Stopped) => colors.border_accent,
        None => colors.border_subtle,
    };

    let mut el = div()
        .id(SharedString::from(format!(
            "kanban-card-{}",
            ticket_id.as_str()
        )))
        .p_2p5()
        .rounded_md()
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(rgb(card_border))
        .flex()
        .flex_col()
        .gap_1p5()
        .child(meta_row)
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.text_primary))
                .child(record.title.clone()),
        );

    if let Some(session) = linked_session {
        let session_dot_color = status_color(session.status, colors);
        let mut telemetry_row = div().flex().items_center().flex_wrap().gap_1().child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(colors.bg_panel))
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child(session.host_id.as_str().to_string()),
        );

        if let Some(percent) = session.telemetry.context_used_percent {
            telemetry_row = telemetry_row.child(
                div()
                    .text_xs()
                    .text_color(rgb(context_usage_color(
                        ContextUsageLevel::from_percent(percent),
                        colors,
                    )))
                    .child(format!("{percent}%")),
            );
        }

        if let Some(subagents) = session
            .telemetry
            .active_subagents
            .filter(|&count| count > 0)
        {
            telemetry_row = telemetry_row.child(
                div()
                    .text_xs()
                    .text_color(rgb(colors.border_accent))
                    .child(format!("⚡{subagents}")),
            );
        }

        el = el.child(
            div()
                .p_1p5()
                .rounded_sm()
                .bg(rgb(colors.bg_window))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .items_center()
                .gap_2()
                .when_some(buddy_sprite, |row, source| {
                    row.child(
                        img(source)
                            .flex_shrink_0()
                            .size(px(KANBAN_CARD_BUDDY_SPRITE_PX)),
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
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .min_w_0()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .size(px(TICKET_STATUS_DOT_PX))
                                        .rounded_full()
                                        .bg(rgb(session_dot_color)),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(rgb(colors.text_secondary))
                                        .child(session.title.clone()),
                                ),
                        )
                        .child(telemetry_row),
                ),
        );
    }

    if !card.open_blocker_numbers.is_empty() || card.grouped.active_blocker_count > 0 {
        let mut blocker_row = div().flex().items_center().flex_wrap().gap_1();
        for &blocker_num in &card.open_blocker_numbers {
            blocker_row = blocker_row.child(
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(colors.bg_panel))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .text_xs()
                    .text_color(rgb(colors.status_attention))
                    .child(format!("blocked by #{blocker_num}")),
            );
        }
        let shown = u32::try_from(card.open_blocker_numbers.len()).unwrap_or(u32::MAX);
        if card.grouped.active_blocker_count > shown {
            let remaining = card.grouped.active_blocker_count.saturating_sub(shown);
            let label = if shown == 0 {
                format!("{remaining} blocked")
            } else {
                format!("+{remaining} blocked")
            };
            blocker_row = blocker_row.child(
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(colors.bg_panel))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .text_xs()
                    .text_color(rgb(colors.status_attention))
                    .child(label),
            );
        }
        el = el.child(blocker_row);
    }

    let safe_url = is_safe_openable_url(&record.url).then(|| record.url.clone());
    let mut actions_row = div()
        .pt_1()
        .flex()
        .items_center()
        .justify_between()
        .gap_1p5();

    if let Some(url) = safe_url {
        actions_row = actions_row.child(
            div()
                .id(SharedString::from(format!(
                    "kanban-github-{}",
                    ticket_id.as_str()
                )))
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
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, _window, cx| {
                        cx.stop_propagation();
                        shell.open_safe_ticket_url(&url, cx);
                    }),
                )
                .child("GitHub ↗"),
        );
    } else {
        actions_row = actions_row.child(div());
    }

    if linked_session.is_some() {
        let focus_card_id = ticket_id.clone();
        let focus_button_id = ticket_id.clone();
        el = el
            .cursor_pointer()
            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, _, window, cx| {
                    cx.stop_propagation();
                    shell.focus_ticket_from_kanban(&focus_card_id, window, cx);
                }),
            );
        actions_row = actions_row.child(
            div()
                .id(SharedString::from(format!(
                    "kanban-focus-{}",
                    ticket_id.as_str()
                )))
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
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.focus_ticket_from_kanban(&focus_button_id, window, cx);
                    }),
                )
                .child("Focus"),
        );
    } else if allow_dispatch && card.grouped.active_blocker_count == 0 {
        let dispatch_record = record.clone();
        actions_row = actions_row.child(
            div()
                .id(SharedString::from(format!(
                    "kanban-dispatch-{}",
                    ticket_id.as_str()
                )))
                .px_2()
                .py_0p5()
                .rounded_sm()
                .cursor_pointer()
                .bg(rgb(colors.accent_primary))
                .hover(|style| style.bg(rgb(colors.accent_primary_hover)))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.text_primary))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, window, cx| {
                        cx.stop_propagation();
                        shell.open_dispatch_launcher(dispatch_record.clone(), window, cx);
                    }),
                )
                .child("Dispatch"),
        );
    }

    el.child(actions_row)
}

#[cfg(test)]
mod tests {
    use code_buddy_core::{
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
            state.resolve_repo_root_for_host(&remote_repo, Some(&code_buddy_core::HostKind::Local)),
            None
        );
        Ok(())
    }

    #[test]
    fn update_loading_flag_tracks_only_active_session_lookup_in_current_repo_mode()
    -> Result<(), CoreError> {
        let mut state = TicketsPanelState::new(TicketsConfig::default(), None);
        state.filter = TicketFilter::CurrentRepo;

        let active_key = (
            HostId::new("mini"),
            "/Volumes/Tabletop/Office/a".to_string(),
        );
        let other_key = (
            HostId::new("mini"),
            "/Volumes/Tabletop/Office/b".to_string(),
        );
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
        let repo_a = RepoSlug::parse("constdecimalserrno/alpha")?;
        let repo_b = RepoSlug::parse("constdecimalserrno/beta")?;

        state.record_repo_synced(&repo_a, 10_000);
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
        let repo = RepoSlug::parse("constdecimalserrno/code-buddy")?;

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
        assert!(!state.poll_status_bar_changed_if_visible(true, true, 1_500));
        assert!(!state.poll_status_bar_changed_if_visible(true, true, 15_999));
        assert!(state.poll_status_bar_changed_if_visible(true, true, 16_000));
        assert!(!state.poll_status_bar_changed_if_visible(true, true, 30_000));
        assert!(state.poll_status_bar_changed_if_visible(true, true, 61_000));

        state.status_error = Some("rate limit exceeded".into());
        assert!(!state.poll_status_bar_changed_if_visible(true, true, 121_000));

        let other_repo = RepoSlug::parse("constdecimalserrno/other")?;
        state.status_error = None;
        state.filter = TicketFilter::CurrentRepo;
        state.current_repo = Some(repo);
        assert!(state.poll_status_bar_changed_if_visible(true, true, 61_000));
        state.record_repo_synced(&other_repo, 62_000);
        assert!(!state.poll_status_bar_changed_if_visible(true, true, 62_500));
        Ok(())
    }

    #[test]
    fn kanban_modal_state_transitions_and_ease_out_cubic_boundaries() {
        use super::{
            KANBAN_CLOSE_DURATION_MS, KANBAN_OPEN_DURATION_MS, KanbanModalState, ease_out_cubic,
        };

        assert_eq!(KANBAN_OPEN_DURATION_MS, 200);
        assert_eq!(KANBAN_CLOSE_DURATION_MS, 160);
        assert_eq!(ease_out_cubic(-1.0), 0.0);
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert!((ease_out_cubic(0.5) - 0.875).abs() < 1e-6);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert_eq!(ease_out_cubic(2.0), 1.0);
        assert_eq!(ease_out_cubic(f32::NAN), 1.0);

        let mut modal = KanbanModalState::Closed;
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
        assert_eq!(modal, KanbanModalState::Open);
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
        assert_eq!(modal, KanbanModalState::Closed);
        assert!(!modal.is_visible());
        assert!(!modal.is_animating());
        assert_eq!(modal.visual_progress(2_160), 0.0);
    }

    #[test]
    fn kanban_modal_state_mid_flight_reversal_and_blur_snap() {
        use super::KanbanModalState;

        let mut modal = KanbanModalState::Closed;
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
        assert_eq!(modal, KanbanModalState::Open);

        modal.start_close(500);
        assert!(modal.snap_on_blur());
        assert_eq!(modal, KanbanModalState::Closed);
        assert!(!modal.snap_on_blur());

        modal.start_open(600);
        assert!(modal.snap_on_blur());
        assert_eq!(modal, KanbanModalState::Open);
        assert!(!modal.snap_on_blur());
    }

    #[test]
    fn kanban_sheet_rect_clamps_narrow_viewports_and_interpolates_from_anchor_to_target() {
        use super::{
            KanbanSheetRect, compute_kanban_anchor_rect, compute_kanban_target_rect,
            kanban_backdrop_rgba,
        };

        let anchor = compute_kanban_anchor_rect(1360.0, 860.0, Some(296.0));
        let target = compute_kanban_target_rect(1360.0, 860.0);
        assert!((anchor.left_px - (1360.0 - 296.0)).abs() < 1e-4);
        assert_eq!(anchor.width_px, 296.0);
        assert!(target.width_px <= 1280.0 && target.width_px >= 1000.0);
        assert!(target.left_px >= 28.0);
        assert!(target.top_px >= 28.0);
        assert_eq!(KanbanSheetRect::lerp(anchor, target, 0.0), anchor);
        assert_eq!(KanbanSheetRect::lerp(anchor, target, 1.0), target);

        let mid = KanbanSheetRect::lerp(anchor, target, 0.5);
        assert!((mid.width_px - (anchor.width_px + target.width_px) * 0.5).abs() < 1e-4);

        let narrow_target = compute_kanban_target_rect(360.0, 260.0);
        assert!(narrow_target.left_px >= 0.0);
        assert!(narrow_target.top_px >= 0.0);
        assert!(narrow_target.left_px + narrow_target.width_px <= 360.0 + 1e-4);
        assert!(narrow_target.top_px + narrow_target.height_px <= 260.0 + 1e-4);

        let fallback_anchor = compute_kanban_anchor_rect(1360.0, 860.0, None);
        assert!(fallback_anchor.left_px > 900.0);
        assert!(fallback_anchor.left_px + fallback_anchor.width_px <= 1360.0);

        let degenerate = compute_kanban_target_rect(f32::NAN, -20.0);
        assert!(degenerate.left_px.is_finite() && degenerate.width_px.is_finite());
        assert!(degenerate.width_px > 0.0 && degenerate.height_px > 0.0);

        assert_eq!(kanban_backdrop_rgba(0.0), 0x0000_0000);
        assert_eq!(kanban_backdrop_rgba(1.0), 0x0000_0080);
        assert!(kanban_backdrop_rgba(0.5) > 0 && kanban_backdrop_rgba(0.5) < 0x0000_0080);
        assert_eq!(kanban_backdrop_rgba(f32::NAN), 0x0000_0000);
    }
}
