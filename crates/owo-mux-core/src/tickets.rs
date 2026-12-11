use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
#[cfg(any(test, feature = "sim"))]
use std::sync::Mutex;

use crate::agents::{AgentRegistry, DEFAULT_AGENT_FALLBACK};
use crate::controller::CockpitController;
use crate::domain::{HostId, Session, SessionId, SessionStatus, Ticket, TicketId, TicketState};
use crate::error::CoreError;
use crate::host_config::{OwoMuxConfig, mux_config_path_for_home};
use crate::selection::is_safe_openable_url;

pub use crate::agents::is_valid_agent_command;

/// Default Host alias used by the 1-click worktree Dispatch launcher when config omits one.
pub const DEFAULT_DISPATCH_HOST: &str = "local";

/// Neutral default coding agent fallback used by worktree Dispatch when config omits `[dispatch].default_agent`.
pub const DEFAULT_DISPATCH_AGENT: &str = DEFAULT_AGENT_FALLBACK;

/// Config path relative to the user's home directory (`~/.config/owo/mux.toml`).
pub const CONFIG_RELATIVE_PATH: &str = ".config/owo/mux.toml";

/// Optional project-owned worktree bootstrap hook run after `git worktree add`.
pub const WORKTREE_SETUP_HOOK_RELATIVE_PATH: &str = ".owo-mux/setup.sh";

/// Canonical label marking a Frontier Ticket as ready for autonomous agent dispatch.
pub const READY_FOR_AGENT_LABEL: &str = "ready-for-agent";

/// Canonical label marking a Ticket as requiring human implementation or sign-off (`docs/agents/triage-labels.md`).
pub const READY_FOR_HUMAN_LABEL: &str = "ready-for-human";

/// Canonical label marking a Ticket awaiting maintainer triage (`docs/agents/triage-labels.md`).
pub const NEEDS_TRIAGE_LABEL: &str = "needs-triage";

/// Canonical label marking a Ticket waiting on reporter clarification (`docs/agents/triage-labels.md`).
pub const NEEDS_INFO_LABEL: &str = "needs-info";

/// Total number of canonical Ticket Runbook steps (`runbook:01-plan` through `runbook:13-human-review`).
pub const RUNBOOK_TOTAL_STEPS: u8 = 13;

/// Maximum runbook step number classified as active agent execution (`runbook:01` through `runbook:12`; Step 13 is Human Review).
const RUNBOOK_ACTIVE_MAX_STEP: u8 = 12;

/// Canonical label marking an open Ticket as actively in progress without a local Session link.
const IN_PROGRESS_LABEL: &str = "in-progress";

/// Namespaced label marking an open Ticket as actively in progress without a local Session link.
const STATUS_IN_PROGRESS_LABEL: &str = "status:in-progress";

/// ASCII case-insensitive prefix identifying Ticket Runbook step labels (`runbook:<NN>-<slug>`).
const RUNBOOK_LABEL_PREFIX: &str = "runbook:";

/// Maximum ASCII decimal digits accepted for a `u8` runbook step number (`1..=255`).
const MAX_RUNBOOK_STEP_DIGITS: usize = 3;

/// Maximum CommonMark ATX heading level (`#` through `######`) recognized while locating a Rollout/Runbook section.
const MAX_MARKDOWN_HEADING_LEVEL: usize = 6;

/// Minimum leading delimiter count (` ``` ` or `~~~`) opening a CommonMark fenced code block.
const MIN_MARKDOWN_CODE_FENCE_LEN: usize = 3;

/// ASCII case-insensitive `"step"` prefix accepted ahead of numbered checklist items (`Step 3: ...`).
const CHECKLIST_STEP_PREFIX: &str = "step";

/// Canonical fallback step names for `runbook:01` through `runbook:13` when a label omits its slug suffix.
const RUNBOOK_CANONICAL_STEP_NAMES: [&str; 13] = [
    "Plan",
    "Workspace",
    "Implement",
    "Reviews",
    "Cleanup",
    "Test",
    "PR",
    "Sign Off",
    "Deploy",
    "Monitor",
    "Teardown",
    "Comment Cleanup",
    "Human Review",
];

/// Maximum length of the slugified title suffix in `owo/<n>-<slug>` worktree branches.
pub const MAX_BRANCH_SLUG_LEN: usize = 48;

/// Fallback branch slug when an issue title contains no ASCII alphanumeric characters.
pub const FALLBACK_BRANCH_SLUG: &str = "ticket";

/// Maximum display length of a Session title derived from a dispatched Ticket.
const MAX_DISPATCH_SESSION_TITLE_LEN: usize = 44;

/// Maximum elapsed milliseconds during which a completed Ticket sync displays `"Updated just now"` (15 seconds avoids noisy 1 Hz timer repaints).
const TICKET_SYNC_JUST_NOW_MAX_MS: u64 = 15_000;

/// Milliseconds per minute used for coarse Ticket sync age buckets (`<1m` boundary and `Updated Nm ago`).
const TICKET_SYNC_MINUTE_MS: u64 = 60_000;

/// Milliseconds per hour used for coarse Ticket sync age buckets (`Updated Nh ago`).
const TICKET_SYNC_HOUR_MS: u64 = 3_600_000;

/// Staleness threshold in milliseconds (>60 seconds) triggering one-shot Ticket auto-refresh on panel open, window focus, or stale `CurrentRepo` switch.
pub const TICKET_SYNC_STALE_THRESHOLD_MS: u64 = 60_000;

/// Periodic auto-refresh interval in milliseconds (5 minutes) while the Tickets Panel is visibly open, focused, and healthy.
pub const TICKET_VISIBLE_AUTO_REFRESH_INTERVAL_MS: u64 = 300_000;

/// Frame duration in milliseconds for the 4 Hz Ticket sync spinner shown in the pinned status bar while syncing (`1000 / 4 = 250 ms`).
pub const TICKET_SPINNER_FRAME_DURATION_MS: u64 = 250;

/// Braille spinner frames cycled at 4 Hz in the pinned Tickets status bar while syncing.
pub const TICKET_SPINNER_FRAMES: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

/// Boxed `Send` future returned by async `TicketSource` trait methods so the trait stays object-safe.
pub type TicketFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, CoreError>> + Send + 'a>>;

/// Lifecycle phase of Tickets repository discovery and GitHub issue synchronization.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TicketSyncPhase {
    /// No background repo discovery or issue fetch is currently running.
    #[default]
    Idle,
    /// Probing local/remote Session working directories to discover GitHub repositories.
    DiscoveringRepos {
        /// Number of directory targets queued for repository discovery.
        target_count: usize,
    },
    /// Progressively fetching open issues across multiple watched repositories.
    SyncingRepos {
        /// Number of repositories completed so far in the current sweep.
        completed: usize,
        /// Total number of repositories scheduled in the current sweep.
        total: usize,
        /// Repository currently being fetched, if one is active.
        current_repo: Option<RepoSlug>,
    },
    /// Fetching open issues for a single active repository (for example on `CurrentRepo` switch).
    SyncingRepo {
        /// Repository whose open issues are currently being fetched.
        repo: RepoSlug,
    },
}

impl TicketSyncPhase {
    /// Returns `true` while any discovery or repository fetch phase is active.
    pub const fn is_syncing(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    /// Lowercase wire identifier serialized in `TicketsStateSnapshot` (`PROG-012`).
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::DiscoveringRepos { .. } => "discovering_repos",
            Self::SyncingRepos { .. } => "syncing_repos",
            Self::SyncingRepo { .. } => "syncing_repo",
        }
    }

    /// Projects `(completed, total, current_repo)` progress fields for `TicketsStateSnapshot`.
    pub fn progress(&self) -> (usize, usize, Option<&RepoSlug>) {
        match self {
            Self::Idle => (0, 0, None),
            Self::DiscoveringRepos { target_count } => (0, *target_count, None),
            Self::SyncingRepos {
                completed,
                total,
                current_repo,
            } => (*completed, *total, current_repo.as_ref()),
            Self::SyncingRepo { repo } => (0, 1, Some(repo)),
        }
    }
}

/// High-level failure category displayed in the compact pinned Tickets status bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketSyncErrorKind {
    /// GitHub API primary or secondary rate limit (HTTP 429 or rate-limit HTTP 403).
    RateLimited,
    /// Missing, expired, or unauthorized GitHub CLI credentials (HTTP 401 or `gh auth login`).
    AuthRequired,
    /// DNS, TLS, SSH, socket, or timeout failure reaching GitHub or a remote Host.
    Network,
    /// Any other unexpected `gh` CLI, parse, or server error.
    Other,
}

impl TicketSyncErrorKind {
    /// Concise user-facing label rendered in the pinned Tickets status bar alongside `Retry`.
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::RateLimited => "Rate limited",
            Self::AuthRequired => "Auth required",
            Self::Network => "Network error",
            Self::Other => "Sync failed",
        }
    }
}

/// Classifies a raw Ticket sync error message into a concise `TicketSyncErrorKind`.
pub fn classify_ticket_sync_error(error_message: &str) -> TicketSyncErrorKind {
    let lower = error_message.to_ascii_lowercase();
    if lower.contains("rate limit")
        || lower.contains("http 429")
        || lower.contains("429 too many")
        || lower.contains("abuse detection")
    {
        return TicketSyncErrorKind::RateLimited;
    }
    if lower.contains("http 401")
        || lower.contains("401 unauthorized")
        || lower.contains("bad credentials")
        || lower.contains("not logged into")
        || lower.contains("gh auth login")
        || lower.contains("requires authentication")
        || lower.contains("token expired")
        || lower.contains("saml enforcement")
    {
        return TicketSyncErrorKind::AuthRequired;
    }
    if lower.contains("error connecting to")
        || lower.contains("check your internet connection")
        || lower.contains("context deadline exceeded")
        || lower.contains("could not resolve host")
        || lower.contains("no such host")
        || lower.contains("temporary failure in name resolution")
        || lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("network is unreachable")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("dial tcp")
        || lower.contains("failed to connect")
        || lower.contains("tls handshake")
        || lower.contains("broken pipe")
        || lower.contains("you are offline")
        || lower.contains("appears to be offline")
        || lower.contains("network offline")
    {
        return TicketSyncErrorKind::Network;
    }
    TicketSyncErrorKind::Other
}

/// Coarse relative-age bucket avoiding 1 Hz repaints on the pinned Tickets status bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelativeSyncAgeBucket {
    /// Strictly less than `TICKET_SYNC_JUST_NOW_MAX_MS` (`<15s`).
    JustNow,
    /// Between `15s` and `<60s`.
    UnderMinute,
    /// Whole minutes between `1m` and `59m`.
    Minutes(u64),
    /// Whole hours (`>=1h`).
    Hours(u64),
}

/// Computes the coarse relative sync age bucket from monotonic timestamps (`last_synced_at_ms`, `now_ms`).
///
/// Deliberately clamps `now_ms < last_synced_at_ms` to `0` (`JustNow`) via `saturating_sub` (`PROG-072`).
pub const fn relative_sync_age_bucket(
    last_synced_at_ms: u64,
    now_ms: u64,
) -> RelativeSyncAgeBucket {
    let elapsed_ms = now_ms.saturating_sub(last_synced_at_ms);
    if elapsed_ms < TICKET_SYNC_JUST_NOW_MAX_MS {
        RelativeSyncAgeBucket::JustNow
    } else if elapsed_ms < TICKET_SYNC_MINUTE_MS {
        RelativeSyncAgeBucket::UnderMinute
    } else if elapsed_ms < TICKET_SYNC_HOUR_MS {
        RelativeSyncAgeBucket::Minutes(elapsed_ms / TICKET_SYNC_MINUTE_MS)
    } else {
        RelativeSyncAgeBucket::Hours(elapsed_ms / TICKET_SYNC_HOUR_MS)
    }
}

/// Formats a coarse, zero-1Hz relative timestamp string (`Updated just now`, `Updated <1m ago`, `Updated Nm ago`, `Updated Nh ago`).
pub fn format_relative_sync_age(last_synced_at_ms: u64, now_ms: u64) -> String {
    match relative_sync_age_bucket(last_synced_at_ms, now_ms) {
        RelativeSyncAgeBucket::JustNow => "Updated just now".to_string(),
        RelativeSyncAgeBucket::UnderMinute => "Updated <1m ago".to_string(),
        RelativeSyncAgeBucket::Minutes(minutes) => format!("Updated {minutes}m ago"),
        RelativeSyncAgeBucket::Hours(hours) => format!("Updated {hours}h ago"),
    }
}

/// Returns the next monotonic millisecond timestamp when `format_relative_sync_age(last_synced_at_ms, t)` will change buckets.
///
/// Deliberately clamps arithmetic at `0` / `u64::MAX` via saturating ops so extreme timestamps never overflow (`PROG-072`).
pub const fn next_relative_age_boundary_ms(last_synced_at_ms: u64, now_ms: u64) -> u64 {
    let elapsed_ms = now_ms.saturating_sub(last_synced_at_ms);
    let next_offset_ms = if elapsed_ms < TICKET_SYNC_JUST_NOW_MAX_MS {
        TICKET_SYNC_JUST_NOW_MAX_MS
    } else if elapsed_ms < TICKET_SYNC_MINUTE_MS {
        TICKET_SYNC_MINUTE_MS
    } else if elapsed_ms < TICKET_SYNC_HOUR_MS {
        let next_minute = (elapsed_ms / TICKET_SYNC_MINUTE_MS).saturating_add(1);
        next_minute.saturating_mul(TICKET_SYNC_MINUTE_MS)
    } else {
        let next_hour = (elapsed_ms / TICKET_SYNC_HOUR_MS).saturating_add(1);
        next_hour.saturating_mul(TICKET_SYNC_HOUR_MS)
    };
    last_synced_at_ms.saturating_add(next_offset_ms)
}

/// Returns `true` when `last_synced_at_ms` is absent or at least `threshold_ms` older than `now_ms`.
///
/// Deliberately clamps `now_ms < synced_at_ms` to `0` via `saturating_sub` (`PROG-072`).
pub const fn is_ticket_sync_stale(
    last_synced_at_ms: Option<u64>,
    now_ms: u64,
    threshold_ms: u64,
) -> bool {
    match last_synced_at_ms {
        None => true,
        Some(synced_at_ms) => now_ms.saturating_sub(synced_at_ms) >= threshold_ms,
    }
}

/// Visual tone driving indicator styling in the pinned Tickets status bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketsStatusTone {
    /// Actively discovering repositories or fetching issues with a 4 Hz spinner.
    Syncing,
    /// Idle with a completed sync timestamp and no active error.
    Healthy,
    /// Idle before any sync has completed.
    Idle,
    /// Idle with a classified sync error and clickable `Retry` control.
    Error(TicketSyncErrorKind),
}

/// Pure inputs required to project the compact pinned Tickets status bar.
#[derive(Debug, Clone, Copy)]
pub struct TicketsStatusBarInput<'a> {
    /// Current sync phase (`Idle`, `DiscoveringRepos`, `SyncingRepos`, or `SyncingRepo`).
    pub phase: &'a TicketSyncPhase,
    /// Monotonic millisecond timestamp of the effective last completed sync, if any.
    pub last_synced_at_ms: Option<u64>,
    /// Current monotonic millisecond clock reading.
    pub now_ms: u64,
    /// Latest transient sync error message, if any.
    pub status_error: Option<&'a str>,
    /// Active Tickets Panel scope filter.
    pub filter: TicketFilter,
    /// Active Session's resolved repository, if any.
    pub current_repo: Option<&'a RepoSlug>,
    /// Total count of deduplicated watched repositories.
    pub watched_repo_count: usize,
}

/// Pure projected view model rendered in the pinned Tickets footer status bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketsStatusBarView {
    /// Visual tone controlling dot vs spinner and text/border colors.
    pub tone: TicketsStatusTone,
    /// Current 4 Hz spinner glyph while syncing, or `None` when idle.
    pub spinner_glyph: Option<&'static str>,
    /// Compact status text (`Discovering repos…`, `Syncing 2/4 · owo-mux…`, `Updated just now · 3 repos`, or error label).
    pub label: String,
    /// `true` when the inline clickable `Retry` button should be displayed.
    pub show_retry: bool,
}

/// Projects live Tickets sync phase, age, scope, and errors into a pure `TicketsStatusBarView`.
///
/// Deliberately clamps `completed + 1` to `total` via `saturating_add` for 1-based step display (`PROG-072`).
pub fn project_tickets_status_bar(input: &TicketsStatusBarInput<'_>) -> TicketsStatusBarView {
    if input.phase.is_syncing() {
        let frame_index = ((input.now_ms / TICKET_SPINNER_FRAME_DURATION_MS)
            % (TICKET_SPINNER_FRAMES.len() as u64)) as usize;
        let spinner_glyph = TICKET_SPINNER_FRAMES[frame_index];
        let label = match input.phase {
            TicketSyncPhase::Idle => String::new(),
            TicketSyncPhase::DiscoveringRepos { .. } => "Discovering repos…".to_string(),
            TicketSyncPhase::SyncingRepos {
                completed,
                total,
                current_repo,
            } => match (total, current_repo) {
                (0, _) => "Syncing repos…".to_string(),
                (total, Some(repo)) => {
                    let current_step = completed.saturating_add(1).min(*total);
                    format!("Syncing {current_step}/{total} · {}…", repo.name())
                }
                (total, None) => format!("Syncing {completed}/{total}…"),
            },
            TicketSyncPhase::SyncingRepo { repo } => format!("Syncing {}…", repo.name()),
        };
        return TicketsStatusBarView {
            tone: TicketsStatusTone::Syncing,
            spinner_glyph: Some(spinner_glyph),
            label,
            show_retry: false,
        };
    }

    if let Some(error_message) = input.status_error {
        let kind = classify_ticket_sync_error(error_message);
        return TicketsStatusBarView {
            tone: TicketsStatusTone::Error(kind),
            spinner_glyph: None,
            label: kind.short_label().to_string(),
            show_retry: true,
        };
    }

    if let Some(synced_at_ms) = input.last_synced_at_ms {
        let age = format_relative_sync_age(synced_at_ms, input.now_ms);
        let label = if input.filter == TicketFilter::CurrentRepo {
            match input.current_repo {
                Some(repo) => format!("{age} · {}", repo.name()),
                None => age,
            }
        } else {
            match input.watched_repo_count {
                0 => age,
                1 => format!("{age} · 1 repo"),
                count => format!("{age} · {count} repos"),
            }
        };
        return TicketsStatusBarView {
            tone: TicketsStatusTone::Healthy,
            spinner_glyph: None,
            label,
            show_retry: false,
        };
    }

    let label = if input.watched_repo_count == 0 {
        "No repos watched".to_string()
    } else {
        "Not synced yet".to_string()
    };
    TicketsStatusBarView {
        tone: TicketsStatusTone::Idle,
        spinner_glyph: None,
        label,
        show_retry: false,
    }
}

/// Computes the next monotonic millisecond wakeup deadline for the Tickets status bar and 5-minute visible auto-refresh.
///
/// Strictly returns `None` whenever `!window_is_active || !tickets_visible` so occluded or hidden Tickets
/// cause zero background wakeups (`#69`). Deliberately clamps deadlines at `u64::MAX` via saturating ops (`PROG-072`).
pub const fn tickets_next_deadline_ms(
    window_is_active: bool,
    tickets_visible: bool,
    phase: &TicketSyncPhase,
    last_synced_at_ms: Option<u64>,
    has_status_error: bool,
    has_watched_repos: bool,
    now_ms: u64,
) -> Option<u64> {
    if !window_is_active || !tickets_visible {
        return None;
    }

    if phase.is_syncing() {
        let next_step = (now_ms / TICKET_SPINNER_FRAME_DURATION_MS).saturating_add(1);
        return Some(next_step.saturating_mul(TICKET_SPINNER_FRAME_DURATION_MS));
    }

    if has_status_error {
        return None;
    }

    let Some(synced_at_ms) = last_synced_at_ms else {
        return None;
    };

    let age_deadline = next_relative_age_boundary_ms(synced_at_ms, now_ms);
    if has_watched_repos {
        let auto_refresh_deadline =
            synced_at_ms.saturating_add(TICKET_VISIBLE_AUTO_REFRESH_INTERVAL_MS);
        if auto_refresh_deadline < age_deadline {
            Some(auto_refresh_deadline)
        } else {
            Some(age_deadline)
        }
    } else {
        Some(age_deadline)
    }
}

/// Returns `true` while the right-hand `Tickets` tab is visibly active (not occluded by an active
/// context override such as Helper or a WASM panel) or the built-in Kanban WebView Session is active.
pub const fn is_tickets_drawer_visible(
    tickets_panel_visible: bool,
    no_context_override: bool,
    kanban_surface_active: bool,
) -> bool {
    (tickets_panel_visible && no_context_override) || kanban_surface_active
}

/// Inputs governing whether a stale (>60s) Tickets auto-refresh should fire on reveal or focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaleTicketsAutoRefreshInput {
    /// Whether the main application window is currently active/focused.
    pub window_is_active: bool,
    /// Whether the Tickets drawer (without context override) or Kanban surface is visible.
    pub tickets_visible: bool,
    /// Whether a full `refresh_tickets` sweep is already in flight.
    pub refresh_in_flight: bool,
    /// Whether any single-repo Ticket fetch is currently in flight.
    pub has_in_flight_repo_fetches: bool,
    /// Whether a prior Tickets sync recorded a status error (pauses auto-refresh until retried).
    pub has_status_error: bool,
    /// Whether at least one watched or discovered repository is already known.
    pub has_watched_repos: bool,
    /// Whether at least one open Session or local cwd can be probed for repository discovery.
    pub has_discovery_targets: bool,
    /// Active Tickets filter scope.
    pub effective_filter: TicketFilter,
    /// Whether the active Session currently resolves to a repository.
    pub has_current_repo: bool,
    /// Monotonic timestamp (ms) of the last successful sync for the active scope, if any.
    pub last_synced_at_ms: Option<u64>,
    /// Current monotonic timestamp (ms).
    pub now_ms: u64,
}

/// Returns `true` when stale (>60s) or never-synced Tickets should auto-refresh on reveal/focus,
/// unblocking initial discovery when `has_discovery_targets` is `true` even before watched repos exist.
pub const fn should_auto_refresh_stale_tickets(input: &StaleTicketsAutoRefreshInput) -> bool {
    if !input.window_is_active
        || !input.tickets_visible
        || input.refresh_in_flight
        || input.has_in_flight_repo_fetches
        || input.has_status_error
        || !(input.has_watched_repos || input.has_discovery_targets)
    {
        return false;
    }
    if matches!(input.effective_filter, TicketFilter::CurrentRepo) && !input.has_current_repo {
        return false;
    }
    is_ticket_sync_stale(
        input.last_synced_at_ms,
        input.now_ms,
        TICKET_SYNC_STALE_THRESHOLD_MS,
    )
}

/// Returns `true` when visibly open, active, healthy Tickets have reached the 5-minute periodic auto-refresh TTL.
pub const fn should_auto_refresh_visible_tickets(
    window_is_active: bool,
    tickets_visible: bool,
    phase: &TicketSyncPhase,
    last_synced_at_ms: Option<u64>,
    has_status_error: bool,
    has_watched_repos: bool,
    now_ms: u64,
) -> bool {
    if !window_is_active
        || !tickets_visible
        || phase.is_syncing()
        || has_status_error
        || !has_watched_repos
    {
        return false;
    }
    match last_synced_at_ms {
        Some(synced_at_ms) => is_ticket_sync_stale(
            Some(synced_at_ms),
            now_ms,
            TICKET_VISIBLE_AUTO_REFRESH_INTERVAL_MS,
        ),
        None => false,
    }
}

/// Validated, ASCII-lowercased `owner/repo` GitHub repository slug.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepoSlug {
    owner: String,
    name: String,
}

impl RepoSlug {
    /// Validates and normalizes an `owner/repo` repository slug, rejecting traversal or malformed input.
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let trimmed = raw.trim();
        let mut parts = trimmed.split('/');
        let Some(owner) = parts.next() else {
            return Err(CoreError::InvalidRepoSlug(raw.to_string()));
        };
        let Some(name) = parts.next() else {
            return Err(CoreError::InvalidRepoSlug(raw.to_string()));
        };
        if parts.next().is_some() || !is_valid_slug_segment(owner) || !is_valid_slug_segment(name) {
            return Err(CoreError::InvalidRepoSlug(raw.to_string()));
        }
        Ok(Self {
            owner: owner.to_ascii_lowercase(),
            name: name.to_ascii_lowercase(),
        })
    }

    /// Returns the normalized repository owner segment.
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// Returns the normalized repository name segment.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the canonical `owner/repo` string.
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    /// Builds the canonical `TicketId` (`owner/repo#<number>`) for an issue in this repository.
    pub fn ticket_id(&self, number: u64) -> TicketId {
        TicketId::new(format!("{}/{}#{number}", self.owner, self.name))
    }

    /// Extracts the `RepoSlug` prefix from a canonical `TicketId` (`owner/repo#<number>`).
    pub fn from_ticket_id(ticket_id: &TicketId) -> Option<Self> {
        let (repo_part, _number_part) = ticket_id.as_str().rsplit_once('#')?;
        Self::parse(repo_part).ok()
    }
}

impl fmt::Display for RepoSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// Returns `true` for non-empty GitHub owner/repo path segments containing only `[A-Za-z0-9._-]` (excluding `.` and `..`).
fn is_valid_slug_segment(segment: &str) -> bool {
    if segment.is_empty() || segment == "." || segment == ".." {
        return false;
    }
    segment
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Returns `true` for non-empty Host aliases free of whitespace/control bytes and not starting with `'-'`.
fn is_valid_host_alias(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && host
            .bytes()
            .all(|byte| !byte.is_ascii_whitespace() && !byte.is_ascii_control())
}

/// Rich Ticket metadata returned by a `TicketSource` adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketRecord {
    pub id: TicketId,
    pub repository: RepoSlug,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub body: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub is_open: bool,
    pub parent_number: Option<u64>,
    pub sub_issue_total: u32,
    pub sub_issue_completed: u32,
    pub open_blocker_count: u32,
    pub blocked_by_numbers: Vec<u64>,
    pub updated_at: Option<String>,
    pub author: Option<String>,
    pub comment_count: u32,
}

impl TicketRecord {
    /// Returns the trimmed Ticket title, falling back to `"Ticket #<number>"` when empty or whitespace-only (`RULE-027`).
    pub fn display_title(&self) -> String {
        let trimmed = self.title.trim();
        if trimmed.is_empty() {
            format!("Ticket #{}", self.number)
        } else {
            trimmed.to_string()
        }
    }

    /// Returns whether the Ticket carries `label` (ASCII case-insensitive).
    pub fn has_label(&self, label: &str) -> bool {
        self.labels
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(label))
    }

    /// Returns whether the Ticket carries the canonical `ready-for-agent` label.
    pub fn is_ready_for_agent(&self) -> bool {
        self.has_label(READY_FOR_AGENT_LABEL)
    }

    /// Returns whether the Ticket carries any human-triage label (`ready-for-human`, `needs-triage`, or `needs-info`).
    pub fn needs_human_triage(&self) -> bool {
        self.has_label(READY_FOR_HUMAN_LABEL)
            || self.has_label(NEEDS_TRIAGE_LABEL)
            || self.has_label(NEEDS_INFO_LABEL)
    }

    /// Returns whether the Ticket is actively moving through agent runbook steps (`1..=12`)
    /// or carries an explicit `in-progress` / `status:in-progress` label while not waiting on human triage (`RULE-027`).
    pub fn is_runbook_in_progress(&self) -> bool {
        if self.needs_human_triage() {
            return false;
        }
        if self.has_label(IN_PROGRESS_LABEL) || self.has_label(STATUS_IN_PROGRESS_LABEL) {
            return true;
        }
        self.runbook_step_progress()
            .is_some_and(|progress| (1..=RUNBOOK_ACTIVE_MAX_STEP).contains(&progress.step_number))
    }

    /// Parses the highest-numbered `runbook:<NN>-<slug>` label on this Ticket, optionally inferring
    /// `total_steps` from a Rollout/Runbook markdown checklist in `self.body` (`RULE-027`).
    ///
    /// Strictly returns `None` when the Ticket carries no valid `runbook:*` label.
    pub fn runbook_step_progress(&self) -> Option<RunbookStepProgress> {
        resolve_runbook_progress_and_checklist(self).map(|(progress, _)| progress)
    }

    /// Projects this record into the lightweight `Ticket` summary tracked by `CockpitController`.
    pub fn to_domain_ticket(
        &self,
        state: TicketState,
        linked_session_id: Option<SessionId>,
    ) -> Ticket {
        Ticket {
            id: self.id.clone(),
            number: self.number,
            repository: self.repository.full_name(),
            title: self.title.clone(),
            state,
            linked_session_id,
        }
    }
}

/// Pluggable async port trait for fetching and updating Tickets from a tracker (`gh` CLI, Linear, Markdown, or sim).
pub trait TicketSource: Send + Sync {
    /// Lists open Tickets for `repo`.
    fn list_open<'a>(&'a self, repo: &'a RepoSlug) -> TicketFuture<'a, Vec<TicketRecord>>;

    /// Fetches a single Ticket by repository and number. Returns `Ok(None)` when not found (PROG-074).
    fn get<'a>(&'a self, repo: &'a RepoSlug, number: u64)
    -> TicketFuture<'a, Option<TicketRecord>>;

    /// Claims a Ticket for the current user (for example `gh issue edit <n> --add-assignee @me`).
    fn claim<'a>(&'a self, repo: &'a RepoSlug, number: u64) -> TicketFuture<'a, ()>;

    /// Posts a comment body onto a Ticket.
    fn comment<'a>(
        &'a self,
        repo: &'a RepoSlug,
        number: u64,
        body: &'a str,
    ) -> TicketFuture<'a, ()>;
}

/// Filter controlling which Tickets appear in the Tickets Panel (`all`, `current-repo`, `frontier`, `active`, or `blocked`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TicketFilter {
    /// Show only open Tickets belonging to the active Session's repository.
    CurrentRepo,
    /// Show open Tickets across all configured and discovered repositories.
    #[default]
    AllWatchedRepos,
    /// Show only unblocked, unclaimed Frontier Tickets.
    Frontier,
    /// Show only Active Tickets (linked to a live Session or moving through active runbook steps).
    Active,
    /// Show only Blocked Tickets with open upstream blockers.
    Blocked,
}

impl TicketFilter {
    /// Parses a case-insensitive Tickets Panel filter wire name (`all`, `current-repo`, `frontier`, `active`, or `blocked`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "all" | "all-watched-repos" => Some(Self::AllWatchedRepos),
            "current-repo" => Some(Self::CurrentRepo),
            "frontier" => Some(Self::Frontier),
            "active" => Some(Self::Active),
            "blocked" => Some(Self::Blocked),
            _ => None,
        }
    }

    /// Lowercase wire identifier for JSON responses and CLI parity (`PROG-012`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AllWatchedRepos => "all",
            Self::CurrentRepo => "current-repo",
            Self::Frontier => "frontier",
            Self::Active => "active",
            Self::Blocked => "blocked",
        }
    }
}

/// A Ticket classified into a Tickets Panel section alongside any linked live Session and active blocker count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupedTicket {
    pub record: TicketRecord,
    pub state: TicketState,
    pub linked_session_id: Option<SessionId>,
    /// Effective open blocker count (native GitHub count when nonzero, otherwise open fallback references).
    pub active_blocker_count: u32,
}

/// Open Tickets grouped into the three canonical Tickets Panel sections.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GroupedTickets {
    pub frontier: Vec<GroupedTicket>,
    pub active: Vec<GroupedTicket>,
    pub blocked: Vec<GroupedTicket>,
}

impl GroupedTickets {
    /// Total count of visible open Tickets across Frontier, Active, and Blocked sections.
    pub fn total_count(&self) -> usize {
        self.frontier.len() + self.active.len() + self.blocked.len()
    }
}

/// Builds a per-repository index of open issue numbers for fallback blocker resolution (`RULE-027`).
fn collect_open_numbers_by_repo(records: &[TicketRecord]) -> HashMap<&RepoSlug, HashSet<u64>> {
    let mut open_numbers_by_repo: HashMap<&RepoSlug, HashSet<u64>> = HashMap::new();
    for record in records {
        if record.is_open {
            open_numbers_by_repo
                .entry(&record.repository)
                .or_default()
                .insert(record.number);
        }
    }
    open_numbers_by_repo
}

/// Returns sorted, deduplicated open upstream blocker issue numbers in the same repository, excluding self-references (`RULE-027`).
fn collect_open_blocker_numbers(
    record: &TicketRecord,
    open_numbers_by_repo: &HashMap<&RepoSlug, HashSet<u64>>,
) -> Vec<u64> {
    let Some(open_in_repo) = open_numbers_by_repo.get(&record.repository) else {
        return Vec::new();
    };
    let mut blockers: Vec<u64> = record
        .blocked_by_numbers
        .iter()
        .copied()
        .filter(|&blocker_number| {
            blocker_number != record.number && open_in_repo.contains(&blocker_number)
        })
        .collect();
    blockers.sort_unstable();
    blockers.dedup();
    blockers
}

/// Returns sorted, deduplicated open upstream blocker issue numbers for `record` resolved against `all_records`, excluding self-references (`RULE-027`).
pub fn resolve_open_blocker_numbers(
    record: &TicketRecord,
    all_records: &[TicketRecord],
) -> Vec<u64> {
    let open_numbers_by_repo = collect_open_numbers_by_repo(all_records);
    collect_open_blocker_numbers(record, &open_numbers_by_repo)
}

/// Computes effective active blocker count from native GitHub count or open fallback references (`RULE-027`).
fn effective_active_blocker_count(record: &TicketRecord, open_fallback_count: usize) -> u32 {
    let fallback_count_u32 = u32::try_from(open_fallback_count).unwrap_or(u32::MAX);
    if record.open_blocker_count > 0 {
        record.open_blocker_count
    } else {
        fallback_count_u32
    }
}

/// Groups open Tickets into Active (linked to a live Session or in active runbook progress), Blocked, and Frontier sections.
///
/// Closed Tickets are omitted. Within Active, Tickets linked to a live Session sort first, followed by
/// unlinked in-progress runbook Tickets in deterministic `(repository, number)` order. Within Frontier,
/// `ready-for-agent` Tickets sort first, followed by deterministic `(repository, number)` order.
pub fn group_tickets(
    records: &[TicketRecord],
    linked_sessions: &HashMap<TicketId, SessionId>,
    filter: TicketFilter,
    current_repo: Option<&RepoSlug>,
) -> GroupedTickets {
    let open_numbers_by_repo = collect_open_numbers_by_repo(records);

    let mut grouped = GroupedTickets::default();

    for record in records {
        if !record.is_open {
            continue;
        }
        if filter == TicketFilter::CurrentRepo {
            let Some(active_repo) = current_repo else {
                continue;
            };
            if &record.repository != active_repo {
                continue;
            }
        }

        let open_blockers = collect_open_blocker_numbers(record, &open_numbers_by_repo);
        let active_blocker_count = effective_active_blocker_count(record, open_blockers.len());

        if let Some(&session_id) = linked_sessions.get(&record.id) {
            grouped.active.push(GroupedTicket {
                record: record.clone(),
                state: TicketState::Active,
                linked_session_id: Some(session_id),
                active_blocker_count,
            });
            continue;
        }

        if active_blocker_count > 0 {
            grouped.blocked.push(GroupedTicket {
                record: record.clone(),
                state: TicketState::Blocked,
                linked_session_id: None,
                active_blocker_count,
            });
        } else if record.is_runbook_in_progress() {
            grouped.active.push(GroupedTicket {
                record: record.clone(),
                state: TicketState::Active,
                linked_session_id: None,
                active_blocker_count: 0,
            });
        } else {
            grouped.frontier.push(GroupedTicket {
                record: record.clone(),
                state: TicketState::Frontier,
                linked_session_id: None,
                active_blocker_count: 0,
            });
        }
    }

    grouped.active.sort_by(|left, right| {
        right
            .linked_session_id
            .is_some()
            .cmp(&left.linked_session_id.is_some())
            .then_with(|| left.record.repository.cmp(&right.record.repository))
            .then_with(|| left.record.number.cmp(&right.record.number))
    });

    grouped.frontier.sort_by(|left, right| {
        right
            .record
            .is_ready_for_agent()
            .cmp(&left.record.is_ready_for_agent())
            .then_with(|| left.record.repository.cmp(&right.record.repository))
            .then_with(|| left.record.number.cmp(&right.record.number))
    });

    grouped.blocked.sort_by(|left, right| {
        left.record
            .repository
            .cmp(&right.record.repository)
            .then_with(|| left.record.number.cmp(&right.record.number))
    });

    match filter {
        TicketFilter::AllWatchedRepos | TicketFilter::CurrentRepo => {}
        TicketFilter::Frontier => {
            grouped.active.clear();
            grouped.blocked.clear();
        }
        TicketFilter::Active => {
            grouped.frontier.clear();
            grouped.blocked.clear();
        }
        TicketFilter::Blocked => {
            grouped.frontier.clear();
            grouped.active.clear();
        }
    }

    grouped
}

/// A Ticket card projected into a 4-column Kanban board alongside sorted open upstream `#n` blockers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KanbanTicket {
    /// Core grouped Ticket metadata, state, linked Session id, and effective active blocker count.
    pub grouped: GroupedTicket,
    /// Sorted, deduplicated open upstream blocker issue numbers in the same repository for `#n` chips.
    pub open_blocker_numbers: Vec<u64>,
}

/// Open Tickets projected into the four Kanban board columns (`Frontier`, `Active`, `Needs Human`, `Blocked`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KanbanBoardColumns {
    /// Unblocked, unlinked Tickets not in active runbook progress and free of human-triage labels (`ready-for-agent` sorted first).
    pub frontier: Vec<KanbanTicket>,
    /// Tickets linked to a live `Running` or `Stopped` Session first, then unblocked unlinked Tickets in active runbook progress.
    pub active: Vec<KanbanTicket>,
    /// Tickets linked to a `NeedsAttention`/`Error` Session first, then unblocked unlinked human-triage Tickets.
    pub needs_human: Vec<KanbanTicket>,
    /// Unlinked Tickets with `active_blocker_count > 0` and upstream `#n` blocker numbers.
    pub blocked: Vec<KanbanTicket>,
}

impl KanbanBoardColumns {
    /// Total count of visible open Tickets across all four Kanban columns.
    pub fn total_count(&self) -> usize {
        self.frontier.len() + self.active.len() + self.needs_human.len() + self.blocked.len()
    }
}

/// Projects open Tickets into four Kanban columns (`Frontier`, `Active`, `Needs Human`, `Blocked`) while leaving `group_tickets` intact.
///
/// Closed Tickets are omitted. `TicketFilter::CurrentRepo` scopes cards to `current_repo`; all other filter
/// variants show all watched repositories so every Kanban column stays populated.
pub fn project_kanban_columns(
    records: &[TicketRecord],
    linked_sessions: &HashMap<TicketId, SessionId>,
    session_statuses: &HashMap<SessionId, SessionStatus>,
    filter: TicketFilter,
    current_repo: Option<&RepoSlug>,
) -> KanbanBoardColumns {
    let open_numbers_by_repo = collect_open_numbers_by_repo(records);
    let mut columns = KanbanBoardColumns::default();

    for record in records {
        if !record.is_open {
            continue;
        }
        if filter == TicketFilter::CurrentRepo {
            let Some(active_repo) = current_repo else {
                continue;
            };
            if &record.repository != active_repo {
                continue;
            }
        }

        let open_blocker_numbers = collect_open_blocker_numbers(record, &open_numbers_by_repo);
        let active_blocker_count =
            effective_active_blocker_count(record, open_blocker_numbers.len());

        if let Some(&session_id) = linked_sessions.get(&record.id) {
            let status = session_statuses.get(&session_id).copied();
            let card = KanbanTicket {
                grouped: GroupedTicket {
                    record: record.clone(),
                    state: TicketState::Active,
                    linked_session_id: Some(session_id),
                    active_blocker_count,
                },
                open_blocker_numbers,
            };
            if matches!(
                status,
                Some(SessionStatus::NeedsAttention | SessionStatus::Error)
            ) {
                columns.needs_human.push(card);
            } else {
                columns.active.push(card);
            }
            continue;
        }

        if active_blocker_count > 0 {
            columns.blocked.push(KanbanTicket {
                grouped: GroupedTicket {
                    record: record.clone(),
                    state: TicketState::Blocked,
                    linked_session_id: None,
                    active_blocker_count,
                },
                open_blocker_numbers,
            });
            continue;
        }

        if record.needs_human_triage() {
            columns.needs_human.push(KanbanTicket {
                grouped: GroupedTicket {
                    record: record.clone(),
                    state: TicketState::Frontier,
                    linked_session_id: None,
                    active_blocker_count: 0,
                },
                open_blocker_numbers: Vec::new(),
            });
        } else if record.is_runbook_in_progress() {
            columns.active.push(KanbanTicket {
                grouped: GroupedTicket {
                    record: record.clone(),
                    state: TicketState::Active,
                    linked_session_id: None,
                    active_blocker_count: 0,
                },
                open_blocker_numbers: Vec::new(),
            });
        } else {
            columns.frontier.push(KanbanTicket {
                grouped: GroupedTicket {
                    record: record.clone(),
                    state: TicketState::Frontier,
                    linked_session_id: None,
                    active_blocker_count: 0,
                },
                open_blocker_numbers: Vec::new(),
            });
        }
    }

    columns.frontier.sort_by(|left, right| {
        right
            .grouped
            .record
            .is_ready_for_agent()
            .cmp(&left.grouped.record.is_ready_for_agent())
            .then_with(|| {
                left.grouped
                    .record
                    .repository
                    .cmp(&right.grouped.record.repository)
            })
            .then_with(|| left.grouped.record.number.cmp(&right.grouped.record.number))
    });

    columns.active.sort_by(|left, right| {
        right
            .grouped
            .linked_session_id
            .is_some()
            .cmp(&left.grouped.linked_session_id.is_some())
            .then_with(|| {
                left.grouped
                    .record
                    .repository
                    .cmp(&right.grouped.record.repository)
            })
            .then_with(|| left.grouped.record.number.cmp(&right.grouped.record.number))
    });

    columns.needs_human.sort_by(|left, right| {
        right
            .grouped
            .linked_session_id
            .is_some()
            .cmp(&left.grouped.linked_session_id.is_some())
            .then_with(|| {
                left.grouped
                    .record
                    .repository
                    .cmp(&right.grouped.record.repository)
            })
            .then_with(|| left.grouped.record.number.cmp(&right.grouped.record.number))
    });

    columns.blocked.sort_by(|left, right| {
        left.grouped
            .record
            .repository
            .cmp(&right.grouped.record.repository)
            .then_with(|| left.grouped.record.number.cmp(&right.grouped.record.number))
    });

    columns
}

/// Parses fallback `Blocked by: #12, #15` lines from an issue body when native dependencies are unavailable.
pub fn extract_fallback_blockers(body: &str) -> Vec<u64> {
    let mut blockers = Vec::new();
    for line in body.lines() {
        let lower = line.trim().to_ascii_lowercase();
        let Some(rest) = lower.strip_prefix("blocked by:") else {
            continue;
        };
        let bytes = rest.as_bytes();
        let mut cursor = 0;
        while cursor < bytes.len() {
            if bytes[cursor] == b'#' {
                let valid_boundary = cursor == 0
                    || matches!(bytes[cursor - 1], b' ' | b'\t' | b',' | b';' | b'(' | b'[');
                if valid_boundary {
                    let digit_start = cursor + 1;
                    let mut digit_end = digit_start;
                    while digit_end < bytes.len() && bytes[digit_end].is_ascii_digit() {
                        digit_end += 1;
                    }
                    if digit_end > digit_start
                        && let Ok(number) = rest[digit_start..digit_end].parse::<u64>()
                        && number > 0
                        && !blockers.contains(&number)
                    {
                        blockers.push(number);
                    }
                    cursor = digit_end;
                    continue;
                }
            }
            cursor += 1;
        }
    }
    blockers
}

/// Parses a fallback `Part of #10` parent reference from an issue body when `parent_issue_url` is absent.
pub fn extract_fallback_parent(body: &str) -> Option<u64> {
    for line in body.lines() {
        let lower = line.trim().to_ascii_lowercase();
        if let Some(after_prefix) = lower.strip_prefix("part of #") {
            let digits_len = after_prefix.bytes().take_while(u8::is_ascii_digit).count();
            if digits_len > 0
                && let Ok(number) = after_prefix[..digits_len].parse::<u64>()
                && number > 0
            {
                return Some(number);
            }
        }
    }
    None
}

/// Parsed `~/.config/owo/mux.toml` settings for watched repositories, Dispatch defaults, and `[agents.*]` profiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketsConfig {
    /// Deduplicated GitHub repositories pinned under `[tickets].watched_repos`.
    pub watched_repos: Vec<RepoSlug>,
    /// Default target Host alias from `[dispatch].default_host`.
    pub default_host: HostId,
    /// Configured `[dispatch].default_agent` or neutral `DEFAULT_DISPATCH_AGENT` fallback (`"zsh"`).
    pub default_agent: String,
    /// Optional `[dispatch].helper_agent` overriding which agent profile OwO Helper launches.
    pub helper_agent: Option<String>,
    /// Optional `[dispatch].helper_model` overriding the `--model` passed when OwO Helper launches.
    pub helper_model: Option<String>,
    /// Optional `[dispatch].helper_effort` overriding the `--effort` passed when OwO Helper launches.
    pub helper_effort: Option<String>,
    /// Mapping of normalized `RepoSlug` to checkout root path from `[repos]`.
    pub repo_paths: BTreeMap<RepoSlug, String>,
    /// Declarative built-in and user-configured `[agents.*]` dispatch profiles.
    pub agents: AgentRegistry,
    /// `true` when `default_agent` was explicitly configured in `mux.toml`.
    default_agent_configured: bool,
}

impl TicketsConfig {
    /// Resolves the canonical config path via `OwoMuxConfig::default_path()` (`RULE-027`).
    pub fn default_path() -> Option<PathBuf> {
        OwoMuxConfig::default_path()
    }

    /// Returns the explicitly configured `[dispatch].default_agent` from `mux.toml`, or `None` when omitted.
    pub fn configured_default_agent(&self) -> Option<&str> {
        self.default_agent_configured
            .then_some(self.default_agent.as_str())
    }
}

impl Default for TicketsConfig {
    fn default() -> Self {
        Self {
            watched_repos: Vec::new(),
            default_host: HostId::new(DEFAULT_DISPATCH_HOST),
            default_agent: DEFAULT_DISPATCH_AGENT.to_string(),
            helper_agent: None,
            helper_model: None,
            helper_effort: None,
            repo_paths: BTreeMap::new(),
            agents: AgentRegistry::builtin(),
            default_agent_configured: false,
        }
    }
}

/// Resolves the canonical `~/.config/owo/mux.toml` path from an explicit `home_dir` via the shared `host_config` helper (`RULE-027`).
pub fn default_config_path(home_dir: &Path) -> PathBuf {
    mux_config_path_for_home(home_dir)
}

/// Parses `~/.config/owo/mux.toml` into a validated `TicketsConfig` (PROG-075).
///
/// Strictly validates `[tickets]`, `[dispatch]`, `[repos]`, and top-level keys (`watched_repos`,
/// `default_host`, `default_agent`). Unrecognized sections (such as `[hosts]` or `[mcp]`) are
/// skipped cleanly so sibling features can store richer TOML in the same file.
// shortcut: minimal TOML subset parser avoids adding a `toml` dependency to zero-dep `owo-mux-core`.
pub fn parse_tickets_config(toml_source: &str) -> Result<TicketsConfig, CoreError> {
    let mut config = TicketsConfig::default();
    let mut current_section = String::new();
    let lines: Vec<&str> = toml_source.lines().collect();
    let mut line_index: usize = 0;

    while line_index < lines.len() {
        let line_number = line_index + 1;
        let stripped = strip_toml_comment(lines[line_index]).trim();
        if stripped.is_empty() {
            line_index += 1;
            continue;
        }

        if let Some(after_open) = stripped.strip_prefix('[') {
            if after_open.starts_with('[') {
                // Skip TOML array-of-tables headers such as `[[hosts]]` belonging to other modules.
                if let Some(inner) = after_open
                    .strip_prefix('[')
                    .and_then(|s| s.strip_suffix("]]"))
                {
                    let trimmed_section = inner.trim();
                    if !trimmed_section.is_empty() {
                        current_section = format!("[[{trimmed_section}]]");
                        line_index += 1;
                        continue;
                    }
                }
            }
            let Some(section_name) = after_open.strip_suffix(']') else {
                return Err(CoreError::InvalidConfig {
                    key: format!("line {line_number}"),
                    message: "unclosed table header".to_string(),
                });
            };
            let trimmed_section = section_name.trim();
            if trimmed_section.is_empty() {
                return Err(CoreError::InvalidConfig {
                    key: format!("line {line_number}"),
                    message: "empty table header".to_string(),
                });
            }
            current_section = trimmed_section.to_string();
            line_index += 1;
            continue;
        }

        if !is_known_tickets_section(&current_section) {
            // Skip entries inside foreign sections (for example `[hosts]` or `[mcp]`) without failing on richer TOML.
            line_index += 1;
            continue;
        }

        let Some((raw_key, raw_value_first_line)) = split_toml_key_value(stripped) else {
            return Err(CoreError::InvalidConfig {
                key: format!("line {line_number}"),
                message: "expected `key = value` entry".to_string(),
            });
        };

        let key = parse_toml_key(raw_key, line_number)?;
        let mut combined_value = raw_value_first_line.trim().to_string();

        if combined_value.starts_with('[') && !array_brackets_balanced(&combined_value) {
            while !array_brackets_balanced(&combined_value) {
                line_index += 1;
                if line_index >= lines.len() {
                    return Err(CoreError::InvalidConfig {
                        key,
                        message: format!("unterminated array starting at line {line_number}"),
                    });
                }
                let continuation = strip_toml_comment(lines[line_index]).trim();
                if !continuation.is_empty() {
                    combined_value.push(' ');
                    combined_value.push_str(continuation);
                }
            }
        }

        apply_config_entry(
            &mut config,
            &current_section,
            &key,
            &combined_value,
            line_number,
        )?;
        line_index += 1;
    }

    config.agents = AgentRegistry::parse_toml(toml_source)?;

    Ok(config)
}

/// Returns `true` for sections owned by `TicketsConfig` (`""`, `"tickets"`, `"dispatch"`, or `"repos"`).
fn is_known_tickets_section(section: &str) -> bool {
    matches!(section, "" | "tickets" | "dispatch" | "repos")
}

/// Validates and applies one `key = value` entry from `section` into `config`, rejecting unknown keys in owned sections.
fn apply_config_entry(
    config: &mut TicketsConfig,
    section: &str,
    key: &str,
    raw_value: &str,
    line_number: usize,
) -> Result<(), CoreError> {
    let qualified_key = if section.is_empty() {
        key.to_string()
    } else {
        format!("{section}.{key}")
    };

    match (section, key) {
        ("" | "tickets", "watched_repos") => {
            let entries = parse_toml_string_array(raw_value, &qualified_key, line_number)?;
            let mut slugs = Vec::with_capacity(entries.len());
            for entry in entries {
                let slug = RepoSlug::parse(&entry).map_err(|_| CoreError::InvalidConfig {
                    key: qualified_key.clone(),
                    message: format!("invalid repo slug `{entry}` at line {line_number}"),
                })?;
                if !slugs.contains(&slug) {
                    slugs.push(slug);
                }
            }
            config.watched_repos = slugs;
        }
        ("" | "dispatch", "default_host") => {
            let host = parse_toml_string(raw_value, &qualified_key, line_number)?;
            let trimmed = host.trim();
            if !is_valid_host_alias(trimmed) {
                return Err(CoreError::InvalidConfig {
                    key: qualified_key,
                    message: format!(
                        "default_host `{trimmed}` must be non-empty, contain no whitespace, and not start with `-` (line {line_number})"
                    ),
                });
            }
            config.default_host = HostId::new(trimmed);
        }
        ("" | "dispatch", "default_agent") => {
            let agent = parse_toml_string(raw_value, &qualified_key, line_number)?;
            let trimmed = agent.trim();
            if !is_valid_agent_command(trimmed) {
                return Err(CoreError::InvalidConfig {
                    key: qualified_key,
                    message: format!(
                        "default_agent `{trimmed}` must be a single command name or path without whitespace (line {line_number})"
                    ),
                });
            }
            config.default_agent = trimmed.to_string();
            config.default_agent_configured = true;
        }
        ("" | "dispatch", "helper_agent") => {
            let agent = parse_toml_string(raw_value, &qualified_key, line_number)?;
            let trimmed = agent.trim();
            if !is_valid_agent_command(trimmed) {
                return Err(CoreError::InvalidConfig {
                    key: qualified_key,
                    message: format!(
                        "helper_agent `{trimmed}` must be a single command name or path without whitespace (line {line_number})"
                    ),
                });
            }
            config.helper_agent = Some(trimmed.to_string());
        }
        ("" | "dispatch", "helper_model") => {
            let model = parse_toml_string(raw_value, &qualified_key, line_number)?;
            let trimmed = model.trim();
            if trimmed.is_empty()
                || trimmed.starts_with('-')
                || trimmed.chars().any(|ch| ch.is_whitespace() || ch == '\0')
            {
                return Err(CoreError::InvalidConfig {
                    key: qualified_key,
                    message: format!(
                        "helper_model `{trimmed}` must be a non-empty model identifier without whitespace or leading `-` (line {line_number})"
                    ),
                });
            }
            config.helper_model = Some(trimmed.to_string());
        }
        ("" | "dispatch", "helper_effort") => {
            let effort = parse_toml_string(raw_value, &qualified_key, line_number)?;
            let trimmed = effort.trim();
            if trimmed.is_empty()
                || trimmed.starts_with('-')
                || trimmed.chars().any(|ch| ch.is_whitespace() || ch == '\0')
            {
                return Err(CoreError::InvalidConfig {
                    key: qualified_key,
                    message: format!(
                        "helper_effort `{trimmed}` must be a non-empty effort level without whitespace or leading `-` (line {line_number})"
                    ),
                });
            }
            config.helper_effort = Some(trimmed.to_string());
        }
        ("repos", repo_key) => {
            let slug = RepoSlug::parse(repo_key).map_err(|_| CoreError::InvalidConfig {
                key: qualified_key.clone(),
                message: format!("invalid repo slug `{repo_key}` at line {line_number}"),
            })?;
            let path = parse_toml_string(raw_value, &qualified_key, line_number)?;
            let trimmed = path.trim();
            if trimmed.is_empty() || trimmed.contains('\0') {
                return Err(CoreError::InvalidConfig {
                    key: qualified_key,
                    message: format!(
                        "repo path cannot be empty or contain NUL at line {line_number}"
                    ),
                });
            }
            config.repo_paths.insert(slug, trimmed.to_string());
        }
        ("tickets" | "dispatch", _) => {
            return Err(CoreError::InvalidConfig {
                key: qualified_key,
                message: format!("unknown config key at line {line_number}"),
            });
        }
        _ => {
            // Top-level keys belonging to other features stay allowed for forward compatibility.
        }
    }

    Ok(())
}

/// Visits every byte in `input` outside single- and double-quoted TOML string literals.
fn find_unquoted_byte(input: &str, target: u8) -> Option<usize> {
    let mut in_double_quotes = false;
    let mut in_single_quotes = false;
    let mut escaped = false;

    for (index, byte) in input.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double_quotes {
            if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_double_quotes = false;
            }
            continue;
        }
        if in_single_quotes {
            if byte == b'\'' {
                in_single_quotes = false;
            }
            continue;
        }
        match byte {
            b'"' => in_double_quotes = true,
            b'\'' => in_single_quotes = true,
            found if found == target => return Some(index),
            _ => {}
        }
    }
    None
}

/// Returns the prefix of `line` before the first unquoted `#` TOML comment marker.
pub(crate) fn strip_toml_comment(line: &str) -> &str {
    match find_unquoted_byte(line, b'#') {
        Some(comment_index) => &line[..comment_index],
        None => line,
    }
}

/// Splits `line` at its first unquoted `=` into trimmed `(key, value)`.
pub(crate) fn split_toml_key_value(line: &str) -> Option<(&str, &str)> {
    let equals_index = find_unquoted_byte(line, b'=')?;
    Some((line[..equals_index].trim(), line[equals_index + 1..].trim()))
}

/// Parses a bare or quoted TOML key before `=`, returning `CoreError::InvalidConfig` on invalid syntax.
pub(crate) fn parse_toml_key(raw: &str, line_number: usize) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidConfig {
            key: format!("line {line_number}"),
            message: "empty key before `=`".to_string(),
        });
    }
    if trimmed.starts_with('"') || trimmed.starts_with('\'') {
        parse_toml_string(trimmed, &format!("line {line_number}"), line_number)
    } else if trimmed
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        Ok(trimmed.to_string())
    } else {
        Err(CoreError::InvalidConfig {
            key: trimmed.to_string(),
            message: format!("invalid bare key at line {line_number}"),
        })
    }
}

/// Returns `true` once `[` / `]` brackets outside quotes return to depth 0, supporting multi-line TOML arrays.
pub(crate) fn array_brackets_balanced(value: &str) -> bool {
    let mut depth: usize = 0;
    let mut in_double_quotes = false;
    let mut in_single_quotes = false;
    let mut escaped = false;

    for byte in value.bytes() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double_quotes {
            if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_double_quotes = false;
            }
            continue;
        }
        if in_single_quotes {
            if byte == b'\'' {
                in_single_quotes = false;
            }
            continue;
        }
        match byte {
            b'"' => in_double_quotes = true,
            b'\'' => in_single_quotes = true,
            b'[' => {
                // Clamp nesting depth to usize::MAX rather than wrapping on pathological input.
                depth = depth.saturating_add(1);
            }
            b']' => {
                // Clamp unmatched closing brackets to 0 so balance check remains panic-free.
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Parses a comma-separated TOML string array `["a", "b"]` into a `Vec<String>`.
pub(crate) fn parse_toml_string_array(
    raw: &str,
    key: &str,
    line_number: usize,
) -> Result<Vec<String>, CoreError> {
    let trimmed = raw.trim();
    let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Err(CoreError::InvalidConfig {
            key: key.to_string(),
            message: format!("expected string array `[...]` at line {line_number}"),
        });
    };

    let mut items = Vec::new();
    let mut cursor = inner.trim();

    while !cursor.is_empty() {
        let (parsed, rest) = consume_toml_string(cursor, key, line_number)?;
        items.push(parsed);
        let after_ws = rest.trim_start();
        if after_ws.is_empty() {
            break;
        }
        let Some(after_comma) = after_ws.strip_prefix(',') else {
            return Err(CoreError::InvalidConfig {
                key: key.to_string(),
                message: format!("expected `,` between array items at line {line_number}"),
            });
        };
        cursor = after_comma.trim_start();
    }

    Ok(items)
}

/// Parses a single TOML quoted string value, rejecting unexpected trailing tokens.
pub(crate) fn parse_toml_string(
    raw: &str,
    key: &str,
    line_number: usize,
) -> Result<String, CoreError> {
    let (parsed, rest) = consume_toml_string(raw.trim(), key, line_number)?;
    if !rest.trim().is_empty() {
        return Err(CoreError::InvalidConfig {
            key: key.to_string(),
            message: format!("unexpected trailing characters after string at line {line_number}"),
        });
    }
    Ok(parsed)
}

/// Consumes one leading single- or double-quoted TOML string from `input`, returning `(decoded, remainder)`.
fn consume_toml_string<'a>(
    input: &'a str,
    key: &str,
    line_number: usize,
) -> Result<(String, &'a str), CoreError> {
    if let Some(after_quote) = input.strip_prefix('\'') {
        let Some(end_index) = after_quote.find('\'') else {
            return Err(CoreError::InvalidConfig {
                key: key.to_string(),
                message: format!("unterminated single-quoted string at line {line_number}"),
            });
        };
        return Ok((
            after_quote[..end_index].to_string(),
            &after_quote[end_index + 1..],
        ));
    }

    let Some(after_quote) = input.strip_prefix('"') else {
        return Err(CoreError::InvalidConfig {
            key: key.to_string(),
            message: format!("expected quoted string at line {line_number}"),
        });
    };

    let mut output = String::new();
    let mut chars = after_quote.char_indices();
    while let Some((index, ch)) = chars.next() {
        match ch {
            '"' => return Ok((output, &after_quote[index + 1..])),
            '\\' => {
                let Some((_, escaped)) = chars.next() else {
                    return Err(CoreError::InvalidConfig {
                        key: key.to_string(),
                        message: format!("unterminated escape sequence at line {line_number}"),
                    });
                };
                match escaped {
                    '"' => output.push('"'),
                    '\\' => output.push('\\'),
                    'n' => output.push('\n'),
                    'r' => output.push('\r'),
                    't' => output.push('\t'),
                    other => {
                        return Err(CoreError::InvalidConfig {
                            key: key.to_string(),
                            message: format!(
                                "unsupported escape `\\{other}` at line {line_number}"
                            ),
                        });
                    }
                }
            }
            other => output.push(other),
        }
    }

    Err(CoreError::InvalidConfig {
        key: key.to_string(),
        message: format!("unterminated double-quoted string at line {line_number}"),
    })
}

/// Extracts a GitHub `RepoSlug` from standard HTTPS, SSH, or `git://` remote URLs.
pub fn parse_github_remote_url(remote_url: &str) -> Option<RepoSlug> {
    let trimmed = remote_url.trim();
    let path_part = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .or_else(|| trimmed.strip_prefix("git@github.com:"))
        .or_else(|| trimmed.strip_prefix("ssh://git@github.com/"))
        .or_else(|| trimmed.strip_prefix("git://github.com/"))?;

    let cleaned = path_part
        .trim_end_matches('/')
        .strip_suffix(".git")
        .unwrap_or(path_part.trim_end_matches('/'));
    RepoSlug::parse(cleaned).ok()
}

/// Merges pinned `config.toml` repos and auto-discovered Session repos without duplicates.
pub fn merge_watched_repos(pinned: &[RepoSlug], discovered: &[RepoSlug]) -> Vec<RepoSlug> {
    let mut merged = Vec::with_capacity(pinned.len() + discovered.len());
    for slug in pinned.iter().chain(discovered.iter()) {
        if !merged.contains(slug) {
            merged.push(slug.clone());
        }
    }
    merged
}

/// Normalizes a Session working directory string, decoding OSC 7 `file://<host>/<path>` URIs
/// and stripping redundant trailing slashes (preserving `"/"`).
pub fn decode_working_directory_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let decoded = if let Some(without_scheme) = trimmed.strip_prefix("file://") {
        let slash_index = without_scheme.find('/')?;
        let encoded_path = &without_scheme[slash_index..];
        percent_decode_path(encoded_path)?
    } else {
        trimmed.to_string()
    };

    if decoded.contains('\0') {
        return None;
    }

    let stripped = decoded.trim_end_matches('/');
    if stripped.is_empty() {
        if decoded.starts_with('/') {
            Some("/".to_string())
        } else {
            None
        }
    } else {
        Some(stripped.to_string())
    }
}

/// Percent-decodes an RFC 3986 URI path segment into valid UTF-8, returning `None` on malformed escapes.
fn percent_decode_path(encoded: &str) -> Option<String> {
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes.get(index + 1..index + 3)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            let hex_str = std::str::from_utf8(hex).ok()?;
            let value = u8::from_str_radix(hex_str, 16).ok()?;
            decoded.push(value);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// Matches a normalized working directory (or OSC 7 URI) against `[repos]` config entries.
///
/// Matches exact checkouts, nested subdirectories, and sibling `<repo>-wt` worktree folders,
/// preferring the longest matching path prefix so nested repositories resolve deterministically.
pub fn match_configured_repo_for_dir(
    dir: &str,
    repo_paths: &BTreeMap<RepoSlug, String>,
) -> Option<RepoSlug> {
    let normalized_dir = decode_working_directory_path(dir)?;
    let mut best: Option<(usize, RepoSlug)> = None;

    for (slug, raw_root) in repo_paths {
        let Some(normalized_root) = decode_working_directory_path(raw_root) else {
            continue;
        };
        if path_matches_prefix(&normalized_dir, &normalized_root) {
            let score = normalized_root.len();
            if best.as_ref().is_none_or(|(best_len, _)| score > *best_len) {
                best = Some((score, slug.clone()));
            }
        }
        if normalized_root != "/" {
            let worktree_parent = format!("{normalized_root}-wt");
            if path_matches_prefix(&normalized_dir, &worktree_parent) {
                let score = worktree_parent.len();
                if best.as_ref().is_none_or(|(best_len, _)| score > *best_len) {
                    best = Some((score, slug.clone()));
                }
            }
        }
    }

    best.map(|(_, slug)| slug)
}

/// Returns `true` when `path` equals `prefix` or sits beneath `prefix/` on a path-segment boundary.
fn path_matches_prefix(path: &str, prefix: &str) -> bool {
    if path == prefix {
        return true;
    }
    if prefix == "/" {
        return path.starts_with('/');
    }
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Replaces cached `TicketRecord` entries for `repo` with `fresh` without touching other repositories.
pub fn merge_repo_ticket_records(
    records: &mut Vec<TicketRecord>,
    repo: &RepoSlug,
    mut fresh: Vec<TicketRecord>,
) {
    records.retain(|existing| &existing.repository != repo);
    records.append(&mut fresh);
}

/// Result of synchronously resolving the active Session's repository from cached and configured state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveRepoResolution {
    /// Resolved immediately from a linked Ticket, `(host_id, normalized_dir)` cache hit, or `[repos]` config.
    Resolved(Option<RepoSlug>),
    /// Cache miss requiring a non-blocking background git/SSH probe for `(host_id, normalized_dir)`.
    NeedsBackgroundLookup {
        host_id: HostId,
        normalized_dir: String,
    },
}

/// Resolves the active Session's GitHub repository without performing blocking I/O.
///
/// Priority:
/// 1. Linked Ticket repository on the active Session.
/// 2. Cached `(session.host_id, normalized_working_dir)` lookup or `[repos]` config match.
/// 3. Background lookup request for an uncached `(session.host_id, normalized_working_dir)`.
/// 4. Process `fallback_process_cwd` on `local_host_id` only when no active Session exists or
///    the active local Session has not reported a working directory yet.
pub fn resolve_active_session_repo(
    controller: &CockpitController,
    repo_paths: &BTreeMap<RepoSlug, String>,
    dir_repo_cache: &HashMap<(HostId, String), Option<RepoSlug>>,
    local_host_id: &HostId,
    fallback_process_cwd: Option<&str>,
) -> ActiveRepoResolution {
    if let Some(session) = controller
        .active_session_id()
        .and_then(|active_id| controller.session(active_id))
    {
        if let Some(linked_repo) = session
            .linked_ticket_id
            .as_ref()
            .and_then(RepoSlug::from_ticket_id)
        {
            return ActiveRepoResolution::Resolved(Some(linked_repo));
        }

        if let Some(raw_dir) = session.working_directory.as_deref() {
            return resolve_host_dir_from_cache_or_config(
                &session.host_id,
                raw_dir,
                repo_paths,
                dir_repo_cache,
            );
        }

        if &session.host_id != local_host_id {
            return ActiveRepoResolution::Resolved(None);
        }
    }

    match fallback_process_cwd {
        Some(raw_cwd) => resolve_host_dir_from_cache_or_config(
            local_host_id,
            raw_cwd,
            repo_paths,
            dir_repo_cache,
        ),
        None => ActiveRepoResolution::Resolved(None),
    }
}

/// Collects deduplicated `(HostId, normalized_dir)` targets across all open Sessions whose
/// working directories are not yet present in `[repos]`, `dir_repo_cache`, or `in_flight_dir_lookups`.
pub fn collect_unprobed_session_dirs(
    controller: &CockpitController,
    repo_paths: &BTreeMap<RepoSlug, String>,
    dir_repo_cache: &HashMap<(HostId, String), Option<RepoSlug>>,
    in_flight_dir_lookups: &HashSet<(HostId, String)>,
) -> Vec<(HostId, String)> {
    let mut seen: HashSet<(HostId, String)> = HashSet::new();
    let mut unprobed = Vec::new();
    for session in controller.sessions() {
        if session
            .linked_ticket_id
            .as_ref()
            .and_then(RepoSlug::from_ticket_id)
            .is_some()
        {
            continue;
        }
        let Some(raw_dir) = session.working_directory.as_deref() else {
            continue;
        };
        let Some(normalized_dir) = decode_working_directory_path(raw_dir) else {
            continue;
        };
        let key = (session.host_id.clone(), normalized_dir.clone());
        if dir_repo_cache.contains_key(&key)
            || in_flight_dir_lookups.contains(&key)
            || match_configured_repo_for_dir(&normalized_dir, repo_paths).is_some()
        {
            continue;
        }
        if seen.insert(key.clone()) {
            unprobed.push(key);
        }
    }
    unprobed
}

/// Synchronously resolves `(host_id, raw_dir)` from `dir_repo_cache` or `[repos]` config, otherwise requesting a background lookup.
fn resolve_host_dir_from_cache_or_config(
    host_id: &HostId,
    raw_dir: &str,
    repo_paths: &BTreeMap<RepoSlug, String>,
    dir_repo_cache: &HashMap<(HostId, String), Option<RepoSlug>>,
) -> ActiveRepoResolution {
    let Some(normalized_dir) = decode_working_directory_path(raw_dir) else {
        return ActiveRepoResolution::Resolved(None);
    };
    if let Some(cached) = dir_repo_cache.get(&(host_id.clone(), normalized_dir.clone())) {
        return ActiveRepoResolution::Resolved(cached.clone());
    }
    if let Some(configured) = match_configured_repo_for_dir(&normalized_dir, repo_paths) {
        return ActiveRepoResolution::Resolved(Some(configured));
    }
    ActiveRepoResolution::NeedsBackgroundLookup {
        host_id: host_id.clone(),
        normalized_dir,
    }
}

/// Input parameters for planning a 1-click worktree Dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchRequest {
    pub ticket: TicketRecord,
    pub repo_root: String,
    pub host_id: HostId,
    pub agent_command: String,
}

/// Pure, transport-agnostic worktree & native CLI Session plan produced before running git/PTY effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchPlan {
    pub ticket_id: TicketId,
    pub repository: RepoSlug,
    pub issue_number: u64,
    pub repo_root: String,
    pub worktree_parent_dir: String,
    pub worktree_path: String,
    pub branch_name: String,
    pub host_id: HostId,
    /// Originating `[agents.*]` profile ID or requested command selector preserved for spawn-time flag resolution.
    pub agent_profile: String,
    pub agent_command: String,
    pub agent_args: Vec<String>,
    pub session_title: String,
    pub buddy_note: String,
}

/// Converts an issue title into a lowercase ASCII branch slug bounded to `MAX_BRANCH_SLUG_LEN`.
pub fn slugify_issue_title(title: &str) -> String {
    let mut slug = String::new();
    let mut last_was_dash = false;

    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_was_dash = false;
        } else if !slug.is_empty() && !last_was_dash {
            slug.push('-');
            last_was_dash = true;
        }
        if slug.len() >= MAX_BRANCH_SLUG_LEN {
            break;
        }
    }

    let trimmed = slug.trim_end_matches('-');
    if trimmed.is_empty() {
        FALLBACK_BRANCH_SLUG.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Returns the opt-in skip-permissions CLI flag for a built-in coding agent profile (`RULE-027`).
pub fn agent_skip_permissions_flag(agent_command: &str) -> Option<&'static str> {
    AgentRegistry::builtin_ref().skip_permissions_flag(agent_command)
}

/// Prepends the coding agent's skip-permissions flag onto `args` when `dangerously_skip_permissions` is enabled,
/// leaving `args` unchanged when disabled, unsupported, or when the flag is already present (`RULE-027`).
pub fn apply_skip_permissions_flag(
    agent_command: &str,
    args: Vec<String>,
    dangerously_skip_permissions: bool,
) -> Vec<String> {
    AgentRegistry::builtin_ref().apply_skip_permissions_flag(
        agent_command,
        args,
        dangerously_skip_permissions,
    )
}

/// Builds the unmodified native CLI arguments for launching an interactive agent seeded with `initial_prompt`.
pub fn build_agent_invocation(agent_command: &str, initial_prompt: &str) -> Vec<String> {
    AgentRegistry::builtin_ref().build_invocation(agent_command, initial_prompt)
}

/// Builds native CLI arguments for launching an interactive agent seeded with `initial_prompt`,
/// prepending the agent's opt-in skip-permissions flag when `dangerously_skip_permissions` is `true` (`RULE-027`).
pub fn build_agent_invocation_with_options(
    agent_command: &str,
    initial_prompt: &str,
    dangerously_skip_permissions: bool,
) -> Vec<String> {
    AgentRegistry::builtin_ref().build_invocation_with_options(
        agent_command,
        initial_prompt,
        dangerously_skip_permissions,
    )
}

/// Replaces control characters with spaces and collapses consecutive whitespace into a single space for single-line prompts (`RULE-027`).
fn sanitize_single_line_text(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut previous_was_space = true;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !previous_was_space {
                cleaned.push(' ');
                previous_was_space = true;
            }
        } else {
            cleaned.push(ch);
            previous_was_space = false;
        }
    }
    if cleaned.ends_with(' ') {
        cleaned.pop();
    }
    cleaned
}

/// Builds a sanitized single-line driver prompt instructing the active Session to spin up a sub-agent for `record` with `/ticket-runbook`.
pub fn build_ticket_dispatch_prompt(record: &TicketRecord) -> String {
    let clean_title = sanitize_single_line_text(&record.display_title());
    let clean_url = sanitize_single_line_text(&record.url);
    if !clean_url.is_empty() && is_safe_openable_url(&clean_url) {
        format!(
            "We're spinning up a sub-agent to work ticket #{} ({clean_title}) end-to-end with /ticket-runbook ({clean_url}).",
            record.number
        )
    } else {
        format!(
            "We're spinning up a sub-agent to work ticket #{} ({clean_title}) in {} end-to-end with /ticket-runbook.",
            record.number, record.repository
        )
    }
}

/// High-level lifecycle stage tone projected for a Ticket Detail status bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketStageTone {
    /// Ticket is closed.
    Closed,
    /// Ticket is linked to a live Session in `Error` state.
    Error,
    /// Ticket requires human attention (linked `NeedsAttention` Session or human-triage label).
    Attention,
    /// Ticket has open upstream blockers.
    Blocked,
    /// Ticket is actively linked to a `Running` or `Stopped` Session.
    Active,
    /// Ticket is unblocked and tagged `ready-for-agent`.
    Ready,
    /// Ticket is open and unblocked on the Frontier without triage escalation.
    Open,
}

/// Parsed `runbook:<NN>-<slug>` step label metadata for Ticket runbook pills and progress popovers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunbookStepProgress {
    /// 1-based step index parsed from the label (`>= 1`).
    pub step_number: u8,
    /// Optional inferred total step count (`Some(13)` for standard 13-step runbook labels or inferred from a Rollout checklist; `None` for custom step numbers without a known total).
    pub total_steps: Option<u8>,
    /// Human-readable step name (for example `"Implement"`, `"PR"`, `"Human Review"`, or a formatted custom slug).
    pub step_name: String,
    /// Original trimmed GitHub label string (for example `"runbook:03-implement"`).
    pub raw_label: String,
}

impl RunbookStepProgress {
    /// Returns the normalized progress fraction `step_number / total_steps` in `0.0..=1.0`, or `None` when `total_steps` is unknown.
    pub fn progress_fraction(&self) -> Option<f32> {
        let total = self.total_steps.filter(|&count| count > 0)?;
        Some((f32::from(self.step_number) / f32::from(total)).clamp(0.0, 1.0))
    }

    /// Formats the compact clickable pill text (`"Step 3/13 · Implement"` when total is known, `"Step 14 · Post Release"` otherwise).
    pub fn pill_label(&self) -> String {
        match self.total_steps {
            Some(total) => format!("Step {}/{} · {}", self.step_number, total, self.step_name),
            None => format!("Step {} · {}", self.step_number, self.step_name),
        }
    }
}

/// Visual completion state of one step row rendered inside the runbook step-progress popover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunbookStepStatus {
    /// Completed prior step or checked-off rollout checklist item (`[x]` / `[X]`).
    Completed,
    /// Active step matching the Ticket's `runbook:<NN>-<slug>` label.
    Current,
    /// Upcoming step or unchecked rollout checklist item (`[ ]`).
    Remaining,
    /// Explicitly skipped / not-applicable rollout checklist item (`[-]`).
    Skipped,
}

/// One ordered step or rollout checklist row displayed inside the runbook step-progress popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunbookPopoverStep {
    /// 1-based step number.
    pub step_number: u8,
    /// Concise human-readable step title.
    pub label: String,
    /// Visual completion status driving icon and highlight styling.
    pub status: RunbookStepStatus,
}

/// Pure view model for the clickable runbook step-progress popover (`RULE-024`, `RULE-027`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunbookProgressPopoverView {
    /// Active parsed `runbook:<NN>-<slug>` summary (with `total_steps` reconciled against any parsed checklist).
    pub progress: RunbookStepProgress,
    /// Ordered step rows shown in the popover (completed, current, remaining, or skipped).
    pub steps: Vec<RunbookPopoverStep>,
    /// Number of steps marked `RunbookStepStatus::Completed`.
    pub completed_count: usize,
    /// `true` when `steps` were parsed from a Rollout/Runbook markdown checklist in `TicketRecord.body`.
    pub from_checklist: bool,
}

impl RunbookProgressPopoverView {
    /// Returns normalized progress fraction matching the popover header summary:
    /// checklist completion ratio when `from_checklist` is `true`, otherwise `progress.progress_fraction()`.
    pub fn progress_fraction(&self) -> Option<f32> {
        if self.from_checklist {
            if self.steps.is_empty() {
                return None;
            }
            Some(((self.completed_count as f32) / (self.steps.len() as f32)).clamp(0.0, 1.0))
        } else {
            self.progress.progress_fraction()
        }
    }
}

/// Sub-issue completion summary projected for the Ticket Detail status bar.
#[derive(Debug, Clone, PartialEq)]
pub struct SubIssueProgress {
    /// Completed sub-issues count, clamped to `total`.
    pub completed: u32,
    /// Total sub-issues count (always positive when present).
    pub total: u32,
    /// Clamped completion fraction `completed / total` in `0.0..=1.0`.
    pub progress_fraction: f32,
}

/// Pure structured status bar projection rendered in the Ticket Detail zoom modal.
#[derive(Debug, Clone, PartialEq)]
pub struct TicketStatusBarView {
    /// Visual tone for the primary stage badge and status accent.
    pub stage_tone: TicketStageTone,
    /// Concise primary stage badge text (`Active · Running`, `Ready for Agent`, `Blocked (2)`, etc.).
    pub stage_label: String,
    /// Effective active blocker count resolved consistently with Drawer and Kanban (`RULE-027`).
    pub active_blocker_count: u32,
    /// Sorted, deduplicated open upstream blocker issue numbers resolved against known open Tickets.
    pub open_blocker_numbers: Vec<u64>,
    /// Optional parsed `runbook:<NN>-<slug>` progress step.
    pub runbook_step: Option<RunbookStepProgress>,
    /// Optional sub-issue completion progress when `record.sub_issue_total > 0`.
    pub sub_issues: Option<SubIssueProgress>,
    /// Compact human-readable updated timestamp summary (for example `"Updated 2026-12-02 17:15 UTC"`).
    pub updated_summary: Option<String>,
}

/// Formats a hyphen/underscore-delimited runbook step slug into concise Title Case (`"pr"` -> `"PR"`).
fn format_runbook_step_slug(slug: &str, fallback: &str) -> String {
    let mut words = Vec::new();
    for raw_word in slug.split(['-', '_']) {
        let trimmed = raw_word.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.eq_ignore_ascii_case("pr") {
            words.push("PR".to_string());
        } else {
            let mut chars = trimmed.chars();
            if let Some(first) = chars.next() {
                let mut formatted = String::new();
                for upper in first.to_uppercase() {
                    formatted.push(upper);
                }
                for rest in chars {
                    for lower in rest.to_lowercase() {
                        formatted.push(lower);
                    }
                }
                words.push(formatted);
            }
        }
    }
    if words.is_empty() {
        fallback.to_string()
    } else {
        words.join(" ")
    }
}

/// Parses any `runbook:<NN>-<slug>` label (or bare canonical `runbook:01`..`13`, ASCII case-insensitive)
/// into structured progress metadata.
///
/// Infers `total_steps = Some(RUNBOOK_TOTAL_STEPS)` only when the label matches a canonical 13-step runbook
/// step; custom step numbers or non-canonical slugs parse cleanly with `total_steps = None`.
pub fn parse_runbook_step_label(label: &str) -> Option<RunbookStepProgress> {
    let trimmed = label.trim();
    let prefix_len = RUNBOOK_LABEL_PREFIX.len();
    if trimmed.len() <= prefix_len
        || !trimmed
            .as_bytes()
            .get(..prefix_len)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(RUNBOOK_LABEL_PREFIX.as_bytes()))
    {
        return None;
    }
    let after_prefix = &trimmed[prefix_len..];
    let digits_len = after_prefix.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 || digits_len > MAX_RUNBOOK_STEP_DIGITS {
        return None;
    }
    let step_number = after_prefix[..digits_len].parse::<u8>().ok()?;
    if step_number == 0 {
        return None;
    }
    let remainder = &after_prefix[digits_len..];
    let canonical_name = usize::from(step_number)
        .checked_sub(1)
        .and_then(|index| RUNBOOK_CANONICAL_STEP_NAMES.get(index).copied());

    let (step_name, is_canonical) = if remainder.is_empty() {
        let name = canonical_name?;
        (name.to_string(), true)
    } else {
        let slug = remainder.strip_prefix('-')?;
        if !slug.chars().any(char::is_alphanumeric) {
            return None;
        }
        let formatted = format_runbook_step_slug(slug, "");
        let matches_canonical =
            canonical_name.is_some_and(|canonical| formatted.eq_ignore_ascii_case(canonical));
        (formatted, matches_canonical)
    };

    Some(RunbookStepProgress {
        step_number,
        total_steps: is_canonical.then_some(RUNBOOK_TOTAL_STEPS),
        step_name,
        raw_label: trimmed.to_string(),
    })
}

/// Parses markdown heading level (`1..=MAX_MARKDOWN_HEADING_LEVEL`) and cleaned heading text from a trimmed line.
fn parse_markdown_heading(line: &str) -> Option<(usize, &str)> {
    let hashes = line.bytes().take_while(|&byte| byte == b'#').count();
    if hashes == 0 || hashes > MAX_MARKDOWN_HEADING_LEVEL {
        return None;
    }
    let after_hashes = &line[hashes..];
    let first_byte = *after_hashes.as_bytes().first()?;
    if first_byte != b' ' && first_byte != b'\t' {
        return None;
    }
    let text = after_hashes.trim().trim_end_matches('#').trim();
    if text.is_empty() {
        None
    } else {
        Some((hashes, text))
    }
}

/// Returns `true` for markdown headings introducing a Rollout or Runbook checklist section.
fn is_runbook_checklist_heading(heading_text: &str) -> bool {
    let lower = heading_text.to_ascii_lowercase();
    lower == "rollout"
        || lower.starts_with("rollout ")
        || lower.starts_with("rollout:")
        || lower == "runbook"
        || lower.starts_with("runbook ")
        || lower.starts_with("runbook:")
}

/// Updates CommonMark fenced code block state (` ``` ` / `~~~`), ignoring inline single-line backtick spans
/// and requiring matching fence delimiter and length to close.
fn update_code_fence_state(trimmed: &str, active_fence: &mut Option<(u8, usize)>) -> bool {
    let Some(&first) = trimmed.as_bytes().first() else {
        return false;
    };
    if first != b'`' && first != b'~' {
        return false;
    }
    let fence_len = trimmed.bytes().take_while(|&byte| byte == first).count();
    if fence_len < MIN_MARKDOWN_CODE_FENCE_LEN {
        return false;
    }
    let rest = &trimmed[fence_len..];
    if let Some((open_byte, open_len)) = *active_fence {
        if first == open_byte && fence_len >= open_len && rest.trim().is_empty() {
            *active_fence = None;
            return true;
        }
        return false;
    }
    if first == b'`' && rest.as_bytes().contains(&b'`') {
        return false;
    }
    *active_fence = Some((first, fence_len));
    true
}

/// Strips an optional leading step number (`"1. "`, `"03) "`, `"Step 3: "`, `"Step 3 - "`, `"3 — "`)
/// from a checklist item label without misparsing hyphenated or decimal words like `"64-bit"` or `"1.5x"`.
fn split_leading_step_number(text: &str) -> (Option<u8>, &str) {
    let trimmed = text.trim();
    let step_len = CHECKLIST_STEP_PREFIX.len();
    let candidate = if trimmed.len() > step_len
        && trimmed
            .as_bytes()
            .get(..step_len)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(CHECKLIST_STEP_PREFIX.as_bytes()))
        && trimmed
            .as_bytes()
            .get(step_len)
            .is_some_and(u8::is_ascii_whitespace)
    {
        trimmed[step_len + 1..].trim_start()
    } else {
        trimmed
    };

    let digits_len = candidate.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 || digits_len > MAX_RUNBOOK_STEP_DIGITS {
        return (None, trimmed);
    }
    let Ok(parsed_number) = candidate[..digits_len].parse::<u8>() else {
        return (None, trimmed);
    };
    if parsed_number == 0 {
        return (None, trimmed);
    }
    let after_digits = &candidate[digits_len..];
    let after_delimiter = after_digits
        .strip_prefix('.')
        .or_else(|| after_digits.strip_prefix(')'))
        .or_else(|| after_digits.strip_prefix(':'))
        .or_else(|| {
            let trimmed_sep = after_digits.trim_start();
            trimmed_sep
                .strip_prefix(':')
                .or_else(|| trimmed_sep.strip_prefix('-'))
                .or_else(|| trimmed_sep.strip_prefix('–'))
                .or_else(|| trimmed_sep.strip_prefix('—'))
        });

    let Some(after_delim) = after_delimiter else {
        return (None, trimmed);
    };
    let Some(first_after_delim) = after_delim.chars().next() else {
        return (None, trimmed);
    };
    if !first_after_delim.is_whitespace() {
        return (None, trimmed);
    }
    let label = after_delim.trim_start();
    if label.is_empty() {
        (None, trimmed)
    } else {
        (Some(parsed_number), label)
    }
}

/// Parses one top-level markdown task list line (`- [x] ...`, `- [ ] ...`, `- [-] ...`, or `* [...] ...`).
fn parse_checklist_item_line(line: &str, fallback_step_number: u8) -> Option<RunbookPopoverStep> {
    let after_bullet = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))?
        .trim_start();
    let (status, after_box) = if let Some(rest) = after_bullet
        .strip_prefix("[x]")
        .or_else(|| after_bullet.strip_prefix("[X]"))
    {
        (RunbookStepStatus::Completed, rest)
    } else if let Some(rest) = after_bullet.strip_prefix("[ ]") {
        (RunbookStepStatus::Remaining, rest)
    } else {
        let rest = after_bullet.strip_prefix("[-]")?;
        (RunbookStepStatus::Skipped, rest)
    };

    let first_after = *after_box.as_bytes().first()?;
    if first_after != b' ' && first_after != b'\t' {
        return None;
    }

    let cleaned = sanitize_single_line_text(after_box);
    if cleaned.is_empty() {
        return None;
    }
    let (explicit_number, label_slice) = split_leading_step_number(&cleaned);
    Some(RunbookPopoverStep {
        step_number: explicit_number.unwrap_or(fallback_step_number),
        label: label_slice.to_string(),
        status,
    })
}

/// Extracts top-level markdown task checklist items under a `Rollout` or `Runbook` heading in a Ticket body,
/// ignoring indented nested sub-tasks, unrelated checkboxes outside that section, and fenced code blocks.
///
/// Deliberately clamps sequential fallback step indices at `u8::MAX` via `saturating_add` (`PROG-072`).
pub fn parse_runbook_rollout_checklist(body: &str) -> Vec<RunbookPopoverStep> {
    let mut items = Vec::new();
    let mut active_heading_level: Option<usize> = None;
    let mut active_code_fence: Option<(u8, usize)> = None;
    let mut next_fallback_number: u8 = 1;

    for raw_line in body.lines() {
        let trimmed = raw_line.trim();
        if update_code_fence_state(trimmed, &mut active_code_fence) || active_code_fence.is_some() {
            continue;
        }
        if let Some((level, heading_text)) = parse_markdown_heading(trimmed) {
            if let Some(active_level) = active_heading_level {
                if level <= active_level {
                    if !items.is_empty() {
                        break;
                    }
                    active_heading_level =
                        is_runbook_checklist_heading(heading_text).then_some(level);
                }
            } else if is_runbook_checklist_heading(heading_text) {
                active_heading_level = Some(level);
            }
            continue;
        }
        if active_heading_level.is_none() || items.len() >= usize::from(u8::MAX) {
            continue;
        }
        if raw_line.starts_with('\t') || raw_line.starts_with("  ") {
            continue;
        }
        if let Some(item) = parse_checklist_item_line(trimmed, next_fallback_number) {
            next_fallback_number = item.step_number.saturating_add(1);
            items.push(item);
        }
    }

    items
}

/// Shared single source of truth resolving a Ticket's highest-numbered `runbook:*` label and optional
/// Rollout/Runbook checklist with reconciled `total_steps` (`RULE-027`).
///
/// Deterministically breaks same-step label ties in favor of canonical 13-step labels.
fn resolve_runbook_progress_and_checklist(
    record: &TicketRecord,
) -> Option<(RunbookStepProgress, Vec<RunbookPopoverStep>)> {
    let mut progress = record
        .labels
        .iter()
        .filter_map(|label| parse_runbook_step_label(label))
        .max_by_key(|step| (step.step_number, step.total_steps.is_some()))?;

    let checklist = parse_runbook_rollout_checklist(&record.body);
    if let Some(checklist_max) = checklist.iter().map(|item| item.step_number).max() {
        progress.total_steps = Some(checklist_max.max(progress.step_number));
    }

    Some((progress, checklist))
}

/// Projects `record` into a `RunbookProgressPopoverView` when it carries a valid `runbook:*` label,
/// strictly returning `None` when no `runbook:*` label is present (`RULE-027`).
pub fn project_runbook_progress_popover(
    record: &TicketRecord,
) -> Option<RunbookProgressPopoverView> {
    let (progress, checklist) = resolve_runbook_progress_and_checklist(record)?;

    let (steps, from_checklist) = if !checklist.is_empty() {
        let mut has_current = false;
        let mut mapped: Vec<RunbookPopoverStep> = checklist
            .into_iter()
            .map(|mut item| {
                if !has_current && item.step_number == progress.step_number {
                    item.status = RunbookStepStatus::Current;
                    has_current = true;
                }
                item
            })
            .collect();
        if !has_current {
            mapped.push(RunbookPopoverStep {
                step_number: progress.step_number,
                label: progress.step_name.clone(),
                status: RunbookStepStatus::Current,
            });
            mapped.sort_by_key(|item| item.step_number);
        }
        (mapped, true)
    } else if progress.total_steps == Some(RUNBOOK_TOTAL_STEPS) {
        let mapped = RUNBOOK_CANONICAL_STEP_NAMES
            .iter()
            .enumerate()
            .filter_map(|(index, &canonical_name)| {
                let step_number = u8::try_from(index.checked_add(1)?).ok()?;
                let (label, status) = if step_number < progress.step_number {
                    (canonical_name.to_string(), RunbookStepStatus::Completed)
                } else if step_number == progress.step_number {
                    (progress.step_name.clone(), RunbookStepStatus::Current)
                } else {
                    (canonical_name.to_string(), RunbookStepStatus::Remaining)
                };
                Some(RunbookPopoverStep {
                    step_number,
                    label,
                    status,
                })
            })
            .collect();
        (mapped, false)
    } else {
        let mapped = (1..=progress.step_number)
            .map(|step_number| {
                if step_number < progress.step_number {
                    RunbookPopoverStep {
                        step_number,
                        label: format!("Step {step_number}"),
                        status: RunbookStepStatus::Completed,
                    }
                } else {
                    RunbookPopoverStep {
                        step_number,
                        label: progress.step_name.clone(),
                        status: RunbookStepStatus::Current,
                    }
                }
            })
            .collect();
        (mapped, false)
    };

    let completed_count = steps
        .iter()
        .filter(|step| step.status == RunbookStepStatus::Completed)
        .count();

    Some(RunbookProgressPopoverView {
        progress,
        steps,
        completed_count,
        from_checklist,
    })
}

/// Parses a fixed-width ASCII decimal integer slice (`YYYY`, `MM`, `DD`, `HH`, `MM`, `SS`).
fn parse_ascii_digits_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut acc = 0u32;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        acc = acc.checked_mul(10)?.checked_add(u32::from(byte - b'0'))?;
    }
    Some(acc)
}

/// Returns the number of calendar days in `(year, month)` for the proleptic Gregorian calendar.
const fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Converts a validated Gregorian `(year, month, day)` date to signed days since `1970-01-01` (Howard Hinnant algorithm).
const fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let adjusted_year = year - if month <= 2 { 1 } else { 0 };
    let era = if adjusted_year >= 0 {
        adjusted_year
    } else {
        adjusted_year - 399
    } / 400;
    let yoe = (adjusted_year - era * 400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Parses an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`, optional fractional seconds or `+00:00`) into Unix epoch seconds.
pub fn parse_iso8601_utc_epoch_secs(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }

    let year = i64::from(parse_ascii_digits_u32(&bytes[0..4])?);
    let month = parse_ascii_digits_u32(&bytes[5..7])?;
    let day = parse_ascii_digits_u32(&bytes[8..10])?;
    let hour = parse_ascii_digits_u32(&bytes[11..13])?;
    let minute = parse_ascii_digits_u32(&bytes[14..16])?;
    let second = parse_ascii_digits_u32(&bytes[17..19])?;

    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }

    let mut rest = &trimmed[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_len = after_dot
            .bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if frac_len == 0 {
            return None;
        }
        rest = &after_dot[frac_len..];
    }

    let tz_offset_secs: i64 = if rest.eq_ignore_ascii_case("Z") {
        0
    } else if rest.len() == 6 && matches!(rest.as_bytes()[0], b'+' | b'-') && rest.as_bytes()[3] == b':' {
        let tz_bytes = rest.as_bytes();
        let tz_h = i64::from(parse_ascii_digits_u32(&tz_bytes[1..3])?);
        let tz_m = i64::from(parse_ascii_digits_u32(&tz_bytes[4..6])?);
        if tz_h > 23 || tz_m > 59 {
            return None;
        }
        let magnitude = tz_h * 3600 + tz_m * 60;
        if tz_bytes[0] == b'+' {
            magnitude
        } else {
            -magnitude
        }
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    let utc_secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))?
        .checked_sub(tz_offset_secs)?;
    u64::try_from(utc_secs).ok()
}

/// Formats a concise coarse relative age label (`now`, `5m`, `3h`, `4d`, `2mo`, `1y`) without 1 Hz churn.
///
/// Deliberately clamps `now_epoch_secs < updated_epoch_secs` to `0` (`"now"`) via `saturating_sub` (`PROG-072`).
pub fn format_compact_relative_age(updated_epoch_secs: u64, now_epoch_secs: u64) -> String {
    const SECS_PER_MINUTE: u64 = 60;
    const SECS_PER_HOUR: u64 = 3_600;
    const SECS_PER_DAY: u64 = 86_400;
    const SECS_PER_MONTH: u64 = 30 * SECS_PER_DAY;
    const SECS_PER_YEAR: u64 = 365 * SECS_PER_DAY;

    let elapsed = now_epoch_secs.saturating_sub(updated_epoch_secs);
    if elapsed < SECS_PER_MINUTE {
        "now".to_string()
    } else if elapsed < SECS_PER_HOUR {
        format!("{}m", elapsed / SECS_PER_MINUTE)
    } else if elapsed < SECS_PER_DAY {
        format!("{}h", elapsed / SECS_PER_HOUR)
    } else if elapsed < SECS_PER_MONTH {
        format!("{}d", elapsed / SECS_PER_DAY)
    } else if elapsed < SECS_PER_YEAR {
        format!("{}mo", elapsed / SECS_PER_MONTH)
    } else {
        format!("{}y", elapsed / SECS_PER_YEAR)
    }
}

/// Formats an optional GitHub ISO-8601 `updated_at` string as a concise relative age (`now`, `12m`, `3h`, `2d`).
pub fn format_ticket_relative_updated_at(
    updated_at: Option<&str>,
    now_epoch_secs: u64,
) -> Option<String> {
    let epoch_secs = parse_iso8601_utc_epoch_secs(updated_at?)?;
    Some(format_compact_relative_age(epoch_secs, now_epoch_secs))
}

/// Formats an optional GitHub ISO-8601 `updated_at` timestamp into a compact single-line summary.
fn format_ticket_updated_summary(raw: Option<&str>) -> Option<String> {
    let cleaned = sanitize_single_line_text(raw?);
    if cleaned.is_empty() {
        return None;
    }
    if let Some((date_part, time_part)) = cleaned.split_once('T')
        && date_part.len() == 10
        && date_part.is_ascii()
        && let Some(hhmm) = time_part.get(..5)
    {
        let bytes = hhmm.as_bytes();
        if bytes[0].is_ascii_digit()
            && bytes[1].is_ascii_digit()
            && bytes[2] == b':'
            && bytes[3].is_ascii_digit()
            && bytes[4].is_ascii_digit()
        {
            let suffix = if time_part.ends_with('Z') || time_part.ends_with('z') {
                " UTC"
            } else {
                ""
            };
            return Some(format!("Updated {date_part} {hhmm}{suffix}"));
        }
    }
    Some(format!("Updated {cleaned}"))
}

/// Projects `record` and its optional `linked_session` into a structured `TicketStatusBarView` for the Ticket Detail modal,
/// resolving fallback `blocked_by_numbers` against open issues in `all_records` identically to Drawer and Kanban (`RULE-027`).
pub fn project_ticket_status_bar(
    record: &TicketRecord,
    linked_session: Option<&Session>,
    all_records: &[TicketRecord],
) -> TicketStatusBarView {
    let open_blocker_numbers = resolve_open_blocker_numbers(record, all_records);
    let active_blocker_count = effective_active_blocker_count(record, open_blocker_numbers.len());

    let (stage_tone, stage_label) = if !record.is_open {
        (TicketStageTone::Closed, "Closed".to_string())
    } else if let Some(session) = linked_session {
        match session.status {
            SessionStatus::Error => (TicketStageTone::Error, "Session Error".to_string()),
            SessionStatus::NeedsAttention => {
                (TicketStageTone::Attention, "Needs Attention".to_string())
            }
            SessionStatus::Running => (TicketStageTone::Active, "Active · Running".to_string()),
            SessionStatus::Stopped => (TicketStageTone::Active, "Active · Stopped".to_string()),
        }
    } else if active_blocker_count > 0 {
        (
            TicketStageTone::Blocked,
            format!("Blocked ({active_blocker_count})"),
        )
    } else if record.has_label(READY_FOR_HUMAN_LABEL) {
        (TicketStageTone::Attention, "Ready for Human".to_string())
    } else if record.has_label(NEEDS_TRIAGE_LABEL) {
        (TicketStageTone::Attention, "Needs Triage".to_string())
    } else if record.has_label(NEEDS_INFO_LABEL) {
        (TicketStageTone::Attention, "Needs Info".to_string())
    } else if record.is_ready_for_agent() {
        (TicketStageTone::Ready, "Ready for Agent".to_string())
    } else {
        (TicketStageTone::Open, "Frontier".to_string())
    };

    let runbook_step = record.runbook_step_progress();

    let sub_issues = if record.sub_issue_total > 0 {
        let completed = record.sub_issue_completed.min(record.sub_issue_total);
        let progress_fraction =
            ((completed as f32) / (record.sub_issue_total as f32)).clamp(0.0, 1.0);
        Some(SubIssueProgress {
            completed,
            total: record.sub_issue_total,
            progress_fraction,
        })
    } else {
        None
    };

    let updated_summary = format_ticket_updated_summary(record.updated_at.as_deref());

    TicketStatusBarView {
        stage_tone,
        stage_label,
        active_blocker_count,
        open_blocker_numbers,
        runbook_step,
        sub_issues,
        updated_summary,
    }
}

/// Validates `request` and computes the worktree path (`../<repo>-wt/issue-<n>`), branch (`owo/<n>-<slug>`),
/// and native CLI launch invocation with skip-permissions disabled using the built-in `AgentRegistry`.
pub fn plan_worktree_dispatch(request: &DispatchRequest) -> Result<DispatchPlan, CoreError> {
    plan_worktree_dispatch_with_registry(request, AgentRegistry::builtin_ref(), false)
}

/// Validates `request` and computes the worktree path (`../<repo>-wt/issue-<n>`), branch (`owo/<n>-<slug>`),
/// and native CLI launch invocation, optionally applying the global skip-permissions flag (`RULE-027`).
pub fn plan_worktree_dispatch_with_skip_permissions(
    request: &DispatchRequest,
    dangerously_skip_permissions: bool,
) -> Result<DispatchPlan, CoreError> {
    plan_worktree_dispatch_with_registry(
        request,
        AgentRegistry::builtin_ref(),
        dangerously_skip_permissions,
    )
}

/// Validates `request` and computes the worktree path (`../<repo>-wt/issue-<n>`), branch (`owo/<n>-<slug>`),
/// and native CLI launch invocation resolved through `registry` (`RULE-027`).
pub fn plan_worktree_dispatch_with_registry(
    request: &DispatchRequest,
    registry: &AgentRegistry,
    dangerously_skip_permissions: bool,
) -> Result<DispatchPlan, CoreError> {
    let trimmed_root = request.repo_root.trim().trim_end_matches('/');
    if trimmed_root.is_empty() || trimmed_root.contains('\0') {
        return Err(CoreError::InvalidDispatchRequest {
            field: "repo_root".to_string(),
            message: "repository checkout path cannot be empty or contain NUL".to_string(),
        });
    }
    if request.ticket.number == 0 {
        return Err(CoreError::InvalidDispatchRequest {
            field: "issue_number".to_string(),
            message: "issue number must be positive".to_string(),
        });
    }
    let trimmed_agent = request.agent_command.trim();
    if !is_valid_agent_command(trimmed_agent) {
        return Err(CoreError::InvalidDispatchRequest {
            field: "agent_command".to_string(),
            message: "agent command must be a single command name or path without whitespace"
                .to_string(),
        });
    }
    let trimmed_host = request.host_id.as_str().trim();
    if !is_valid_host_alias(trimmed_host) {
        return Err(CoreError::InvalidDispatchRequest {
            field: "host_id".to_string(),
            message: "host must be non-empty, contain no whitespace, and not start with `-`"
                .to_string(),
        });
    }

    let root_path = Path::new(trimmed_root);
    let repo_dir_name = root_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| CoreError::InvalidDispatchRequest {
            field: "repo_root".to_string(),
            message: format!("cannot derive repository folder name from `{trimmed_root}`"),
        })?;
    let parent_dir = root_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| CoreError::InvalidDispatchRequest {
            field: "repo_root".to_string(),
            message: format!("repository path `{trimmed_root}` must have a parent directory"),
        })?;

    let worktree_parent_dir = parent_dir.join(format!("{repo_dir_name}-wt"));
    let worktree_path = worktree_parent_dir.join(format!("issue-{}", request.ticket.number));
    let slug = slugify_issue_title(&request.ticket.title);
    let branch_name = format!("owo/{}-{slug}", request.ticket.number);

    let single_line_title: String = request
        .ticket
        .title
        .trim()
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let initial_prompt = format!("Work on {} — {single_line_title}", request.ticket.url);
    let resolved_command = registry.resolve_command(trimmed_agent);
    let agent_args = registry.build_invocation_with_options(
        trimmed_agent,
        &initial_prompt,
        dangerously_skip_permissions,
    );

    let raw_session_title = format!("#{} {}", request.ticket.number, request.ticket.title.trim());
    let session_title = truncate_display_title(&raw_session_title, MAX_DISPATCH_SESSION_TITLE_LEN);
    let buddy_note = raw_session_title;

    Ok(DispatchPlan {
        ticket_id: request.ticket.id.clone(),
        repository: request.ticket.repository.clone(),
        issue_number: request.ticket.number,
        repo_root: trimmed_root.to_string(),
        worktree_parent_dir: worktree_parent_dir.to_string_lossy().into_owned(),
        worktree_path: worktree_path.to_string_lossy().into_owned(),
        branch_name,
        host_id: HostId::new(trimmed_host),
        agent_profile: trimmed_agent.to_string(),
        agent_command: resolved_command,
        agent_args,
        session_title,
        buddy_note,
    })
}

/// Truncates `title` to at most `max_chars` Unicode scalar values, appending `'…'` when shortened.
fn truncate_display_title(title: &str, max_chars: usize) -> String {
    let char_count = title.chars().count();
    if char_count <= max_chars {
        return title.to_string();
    }
    // Clamp prefix length to 0 if max_chars is 0 so ellipsis rendering never underflows.
    let prefix: String = title.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

/// Internal mutex-guarded state for `SimTicketSource`.
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Default)]
struct SimTicketState {
    tickets: Vec<TicketRecord>,
    claimed: Vec<(RepoSlug, u64)>,
    comments: Vec<(RepoSlug, u64, String)>,
    fail_next: Option<(String, String)>,
}

/// In-memory `TicketSource` sim shipped behind `test` / `feature = "sim"` (PROG-039, PROG-045).
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Default)]
pub struct SimTicketSource {
    state: Mutex<SimTicketState>,
}

#[cfg(any(test, feature = "sim"))]
impl SimTicketSource {
    /// Creates an empty in-memory simulated Ticket source.
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds or replaces a Ticket record in the simulated store.
    pub fn seed_ticket(&self, record: TicketRecord) -> Result<(), CoreError> {
        let mut guard = self.lock_state()?;
        if let Some(existing) = guard.tickets.iter_mut().find(|candidate| {
            candidate.repository == record.repository && candidate.number == record.number
        }) {
            *existing = record;
        } else {
            guard.tickets.push(record);
        }
        Ok(())
    }

    /// Injects a failure on the next `TicketSource` call.
    pub fn fail_next_call(
        &self,
        context: impl Into<String>,
        message: impl Into<String>,
    ) -> Result<(), CoreError> {
        let mut guard = self.lock_state()?;
        guard.fail_next = Some((context.into(), message.into()));
        Ok(())
    }

    /// Returns all `(repo, number)` pairs recorded by `claim`.
    pub fn claimed_tickets(&self) -> Result<Vec<(RepoSlug, u64)>, CoreError> {
        Ok(self.lock_state()?.claimed.clone())
    }

    /// Returns all `(repo, number, body)` tuples recorded by `comment`.
    pub fn recorded_comments(&self) -> Result<Vec<(RepoSlug, u64, String)>, CoreError> {
        Ok(self.lock_state()?.comments.clone())
    }

    fn lock_state(&self) -> Result<std::sync::MutexGuard<'_, SimTicketState>, CoreError> {
        self.state
            .lock()
            .map_err(|_| CoreError::backend("sim ticket source", "mutex poisoned"))
    }
}

#[cfg(any(test, feature = "sim"))]
impl TicketSource for SimTicketSource {
    fn list_open<'a>(&'a self, repo: &'a RepoSlug) -> TicketFuture<'a, Vec<TicketRecord>> {
        Box::pin(async move {
            let mut guard = self.lock_state()?;
            if let Some((context, message)) = guard.fail_next.take() {
                return Err(CoreError::backend(context, message));
            }
            Ok(guard
                .tickets
                .iter()
                .filter(|ticket| ticket.is_open && &ticket.repository == repo)
                .cloned()
                .collect())
        })
    }

    fn get<'a>(
        &'a self,
        repo: &'a RepoSlug,
        number: u64,
    ) -> TicketFuture<'a, Option<TicketRecord>> {
        Box::pin(async move {
            let mut guard = self.lock_state()?;
            if let Some((context, message)) = guard.fail_next.take() {
                return Err(CoreError::backend(context, message));
            }
            Ok(guard
                .tickets
                .iter()
                .find(|ticket| &ticket.repository == repo && ticket.number == number)
                .cloned())
        })
    }

    fn claim<'a>(&'a self, repo: &'a RepoSlug, number: u64) -> TicketFuture<'a, ()> {
        Box::pin(async move {
            let mut guard = self.lock_state()?;
            if let Some((context, message)) = guard.fail_next.take() {
                return Err(CoreError::backend(context, message));
            }
            guard.claimed.push((repo.clone(), number));
            Ok(())
        })
    }

    fn comment<'a>(
        &'a self,
        repo: &'a RepoSlug,
        number: u64,
        body: &'a str,
    ) -> TicketFuture<'a, ()> {
        Box::pin(async move {
            let mut guard = self.lock_state()?;
            if let Some((context, message)) = guard.fail_next.take() {
                return Err(CoreError::backend(context, message));
            }
            guard
                .comments
                .push((repo.clone(), number, body.to_string()));
            Ok(())
        })
    }
}
