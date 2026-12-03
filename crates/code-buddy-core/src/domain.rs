use std::fmt;

use crate::agent_detect::DetectedAgentKind;

/// Unique identifier for a Host (`local`, `devbox`, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HostId(String);

impl HostId {
    /// Creates a new Host identifier from any string-like value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns the identifier string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for HostId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Transport kind for a Host capable of running coding agent Sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKind {
    /// The local machine running direct native PTYs.
    Local,
    /// A remote SSH Host (such as `devbox`) reached via `tmux -CC`.
    RemoteSsh {
        /// SSH config host alias passed to `ssh` when attaching to the remote `tmux` server.
        alias: String,
    },
}

/// A machine capable of running coding agent terminals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    /// Unique Host identifier used across config, persistence, and JSON-RPC wire payloads.
    pub id: HostId,
    /// Human-readable Host display name rendered in the Sidebar and Keep Alive popover.
    pub label: String,
    /// Transport mechanism (`Local` PTY vs `RemoteSsh` `tmux -CC`) backing Sessions on this Host.
    pub kind: HostKind,
    /// Whether Sessions on this Host survive closing the local laptop lid (`true` for remote Hosts).
    pub is_lid_safe: bool,
}

impl Host {
    /// Builds a local Host whose Sessions obey macOS hardware clamshell sleep.
    pub fn local(id: HostId, label: impl Into<String>) -> Self {
        Self {
            id,
            label: label.into(),
            kind: HostKind::Local,
            is_lid_safe: false,
        }
    }

    /// Builds a remote SSH Host whose Sessions persist independently when the local lid closes.
    pub fn remote_ssh(id: HostId, label: impl Into<String>, ssh_alias: impl Into<String>) -> Self {
        Self {
            id,
            label: label.into(),
            kind: HostKind::RemoteSsh {
                alias: ssh_alias.into(),
            },
            is_lid_safe: true,
        }
    }
}

/// Unique identifier for a persistent terminal Session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(u64);

impl SessionId {
    /// Wraps a raw numeric identifier.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the underlying numeric identifier.
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "session-{}", self.0)
    }
}

/// Live lifecycle status for a Session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStatus {
    /// Terminal process is actively running and producing or awaiting normal work.
    Running,
    /// Agent or shell signaled it needs human input or review (OSC 7501/9/777/133/BEL or silence).
    NeedsAttention,
    /// Underlying terminal process exited cleanly or was stopped.
    Stopped,
    /// Terminal transport or agent reported an error condition.
    Error,
}

impl SessionStatus {
    /// Lowercase wire identifier used in JSON-RPC and MCP responses.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::NeedsAttention => "needs_attention",
            Self::Stopped => "stopped",
            Self::Error => "error",
        }
    }
}

/// Context usage percentage threshold at or above which utilization is classified as `Moderate` (orange; matches the `< 30%` green / `30–59%` orange split).
pub const CONTEXT_USAGE_MODERATE_THRESHOLD_PERCENT: u8 = 30;
/// Context usage percentage threshold at or above which utilization is classified as `High` (red; flags sessions approaching auto-compact at `>= 60%`).
pub const CONTEXT_USAGE_HIGH_THRESHOLD_PERCENT: u8 = 60;

/// Color-coding bucket for a Session's live context window utilization percentage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextUsageLevel {
    /// Below 30% (`0..=29`) — rendered in green (`status_running`).
    Low,
    /// Moderate utilization (`30..=59`) — rendered in orange (`context_warn`).
    Moderate,
    /// High utilization (`60..=100`) — rendered in red (`status_error`).
    High,
}

impl ContextUsageLevel {
    /// Classifies a context window usage percentage (`0..=100`) into `Low`, `Moderate`, or `High`.
    pub const fn from_percent(percent: u8) -> Self {
        if percent < CONTEXT_USAGE_MODERATE_THRESHOLD_PERCENT {
            Self::Low
        } else if percent < CONTEXT_USAGE_HIGH_THRESHOLD_PERCENT {
            Self::Moderate
        } else {
            Self::High
        }
    }
}

/// Live context window usage percentage and active subagent count reported for a Session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SessionTelemetry {
    /// Percentage of the agent's context window currently used (`0..=100`), when known.
    pub context_used_percent: Option<u8>,
    /// Count of active subagents currently running under this Session, when known.
    pub active_subagents: Option<u16>,
}

impl SessionTelemetry {
    /// Returns `true` when neither context usage percentage nor subagent count is populated.
    pub const fn is_empty(self) -> bool {
        self.context_used_percent.is_none() && self.active_subagents.is_none()
    }
}

/// A single persistent terminal process running on a Host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Unique monotonic identifier for this Session within the current app run.
    pub id: SessionId,
    /// User-visible Session title shown in the Sidebar row and Terminal header.
    pub title: String,
    /// Identifier of the Host executing this Session.
    pub host_id: HostId,
    /// Latest known working directory reported via spawn args, OSC 7, or Host cwd probe.
    pub working_directory: Option<String>,
    /// Current detected lifecycle status driving status dots and Buddy pose animations.
    pub status: SessionStatus,
    /// Identifier of the animated Buddy paired 1-to-1 with this Session.
    pub buddy_id: BuddyId,
    /// Linked GitHub Ticket identifier if this Session was dispatched from or attached to a Ticket.
    pub linked_ticket_id: Option<TicketId>,
    /// True when `NeedsAttention` fired while this Session was unfocused and has not yet been acknowledged.
    pub unread_attention: bool,
    /// Live context window usage % and active subagent count scraped from OSC 7501 or terminal footers.
    pub telemetry: SessionTelemetry,
    /// Live coding agent detected for this Session via multi-signal classification.
    pub detected_agent: DetectedAgentKind,
}

/// Unique identifier for a dockable Panel inside the Code Buddy window.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PanelId(String);

impl PanelId {
    /// Creates a new Panel identifier.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns the identifier string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Canonical layout slot for a modular Panel inside the Code Buddy window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PanelSlot {
    /// Left-hand Sessions and Keep Alive navigation rail.
    Sidebar,
    /// Inline animated Buddy sprites displayed alongside Sidebar Session rows.
    BuddiesSliver,
    /// Primary GPU-rendered terminal viewport occupying the center column.
    Terminal,
    /// Tickets tab inside the unified collapsible right-hand drawer.
    Tickets,
    /// Artifacts (`WKWebView`) tab inside the unified collapsible right-hand drawer.
    Artifact,
}

impl PanelSlot {
    /// Lowercase wire identifier used in JSON-RPC and MCP responses.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sidebar => "sidebar",
            Self::BuddiesSliver => "buddies_sliver",
            Self::Terminal => "terminal",
            Self::Tickets => "tickets",
            Self::Artifact => "artifact",
        }
    }
}

/// Active tab inside the unified collapsible right-hand drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RightDrawerTab {
    /// GitHub Issues list, filter controls, and worktree Dispatch launcher.
    Tickets,
    /// Docked `WKWebView` viewer for URLs, local HTML/CSS/SVG, and WASM modules.
    Artifact,
}

impl RightDrawerTab {
    /// Maps this right-drawer tab to its backward-compatible `PanelSlot`.
    pub const fn panel_slot(self) -> PanelSlot {
        match self {
            Self::Tickets => PanelSlot::Tickets,
            Self::Artifact => PanelSlot::Artifact,
        }
    }

    /// Human-readable tab label rendered in the right-drawer switcher and Sidebar toggle.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tickets => "Tickets",
            Self::Artifact => "Artifacts",
        }
    }
}

/// A modular, dockable UI region inside the Code Buddy window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Panel {
    /// Stable string identifier serialized in `list_panels` and layout commands.
    pub id: PanelId,
    /// Canonical layout slot represented by this Panel.
    pub slot: PanelSlot,
    /// Human-readable Panel heading displayed in UI chrome.
    pub title: String,
    /// Whether this Panel is currently visible in the cockpit layout.
    pub visible: bool,
}

/// Unique identifier for an animated pixel-art Buddy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BuddyId(u64);

impl BuddyId {
    /// Wraps a raw numeric identifier.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
}

/// Number of animation frames per pet row in Fitness Frenzy's `pets.png` sprite sheet.
pub const PETS_SHEET_FRAME_COUNT: usize = 8;
/// Number of animation frames per row (`IDLE` / `RUN`) in Fitness Frenzy's `robot_spritesheet_full.png`.
pub const ROBOT_SHEET_FRAME_COUNT: usize = 7;

/// Supported Fitness Frenzy pixel-art sprite pets for a Buddy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuddySpecies {
    /// Mumbo pet sprite (8-frame sheet).
    Mumbo,
    /// Crypto pet sprite (8-frame sheet).
    Crypto,
    /// Lil Coach robot sprite (7-frame sheet).
    LilCoach,
    /// Jumper pet sprite (8-frame sheet).
    Jumper,
    /// Shiney pet sprite (8-frame sheet).
    Shiney,
    /// Mr. Melts pet sprite (8-frame sheet).
    MrMelts,
    /// Cake pet sprite (8-frame sheet).
    Cake,
    /// Caky3 pet sprite (8-frame sheet).
    Caky3,
    /// Mini Coach pet sprite (8-frame sheet).
    MiniCoach,
    /// Bronze trophy cup sprite (8-frame sheet).
    Bronze,
    /// Silver trophy cup sprite (8-frame sheet).
    Silver,
    /// Gold trophy cup sprite (8-frame sheet).
    Gold,
    /// Diamond trophy cup sprite (8-frame sheet).
    Diamond,
}

impl BuddySpecies {
    /// Default 8-pet rotation assigned to newly created Sessions.
    pub const DEFAULT_ROTATION: [Self; 8] = [
        Self::Mumbo,
        Self::Crypto,
        Self::Jumper,
        Self::Shiney,
        Self::MrMelts,
        Self::Cake,
        Self::Caky3,
        Self::MiniCoach,
    ];

    /// Complete roster of built-in Fitness Frenzy Buddy pets, including trophy cups and Mini Coach.
    pub const ALL: [Self; 13] = [
        Self::Mumbo,
        Self::Crypto,
        Self::LilCoach,
        Self::Jumper,
        Self::Shiney,
        Self::MrMelts,
        Self::Cake,
        Self::Caky3,
        Self::MiniCoach,
        Self::Bronze,
        Self::Silver,
        Self::Gold,
        Self::Diamond,
    ];

    /// Picks a deterministic default species for a zero-based sequence index.
    pub const fn from_sequence(sequence_index: usize) -> Self {
        Self::DEFAULT_ROTATION[sequence_index % Self::DEFAULT_ROTATION.len()]
    }

    /// Number of native animation frames in this species' Fitness Frenzy sprite sheet.
    pub const fn frame_count(self) -> usize {
        match self {
            Self::LilCoach => ROBOT_SHEET_FRAME_COUNT,
            Self::Mumbo
            | Self::Crypto
            | Self::Jumper
            | Self::Shiney
            | Self::MrMelts
            | Self::Cake
            | Self::Caky3
            | Self::MiniCoach
            | Self::Bronze
            | Self::Silver
            | Self::Gold
            | Self::Diamond => PETS_SHEET_FRAME_COUNT,
        }
    }

    /// Short plain display label for a Buddy species.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Mumbo => "Mumbo",
            Self::Crypto => "Crypto",
            Self::LilCoach => "Lil Coach",
            Self::Jumper => "Jumper",
            Self::Shiney => "Shiney",
            Self::MrMelts => "Mr. Melts",
            Self::Cake => "Cake",
            Self::Caky3 => "Caky3",
            Self::MiniCoach => "Mini Coach",
            Self::Bronze => "Bronze",
            Self::Silver => "Silver",
            Self::Gold => "Gold",
            Self::Diamond => "Diamond",
        }
    }

    /// Canonical snake_case identifier used in JSON-RPC and MCP payloads.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Mumbo => "mumbo",
            Self::Crypto => "crypto",
            Self::LilCoach => "lil_coach",
            Self::Jumper => "jumper",
            Self::Shiney => "shiney",
            Self::MrMelts => "mr_melts",
            Self::Cake => "cake",
            Self::Caky3 => "caky3",
            Self::MiniCoach => "mini_coach",
            Self::Bronze => "bronze",
            Self::Silver => "silver",
            Self::Gold => "gold",
            Self::Diamond => "diamond",
        }
    }
}

/// The animated Fitness Frenzy pixel-art sprite pet representing a single Session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Buddy {
    /// Unique identifier for this Buddy paired with its Session.
    pub id: BuddyId,
    /// Identifier of the owning Session whose status drives this Buddy's pose.
    pub session_id: SessionId,
    /// Pixel-art species currently rendered for this Buddy.
    pub species: BuddySpecies,
    /// Optional short status note set by an agent via MCP `set_buddy_note`.
    pub note: Option<String>,
}

/// Unique identifier for a tracked Ticket (for example `owner/repo#11`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TicketId(String);

impl TicketId {
    /// Creates a new Ticket identifier.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns the identifier string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TicketId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Grouping state for a Ticket inside the right-hand Tickets Panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketState {
    /// Open Ticket with zero open blockers, ready to be dispatched to an agent.
    Frontier,
    /// Open Ticket currently linked to an active coding agent Session.
    Active,
    /// Open Ticket blocked by one or more still-open dependency Tickets.
    Blocked,
    /// Closed Ticket no longer requiring work.
    Closed,
}

impl TicketState {
    /// Lowercase wire identifier used in JSON-RPC and MCP responses.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Frontier => "frontier",
            Self::Active => "active",
            Self::Blocked => "blocked",
            Self::Closed => "closed",
        }
    }
}

/// A tracked unit of work shown in the Tickets Panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticket {
    /// Canonical Ticket identifier (`owner/repo#number`).
    pub id: TicketId,
    /// GitHub issue number within `repository`.
    pub number: u64,
    /// Repository slug (`owner/repo`) owning this Ticket.
    pub repository: String,
    /// Issue title displayed in the Tickets Panel list.
    pub title: String,
    /// Computed workflow bucket (`Frontier`, `Active`, `Blocked`, or `Closed`).
    pub state: TicketState,
    /// Active Session currently linked to this Ticket, if any.
    pub linked_session_id: Option<SessionId>,
}

/// Unique identifier for a reviewable Artifact.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ArtifactId(String);

impl ArtifactId {
    /// Creates a new Artifact identifier.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

/// Backing resource of an Artifact rendered inside an Artifact Panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactTarget {
    /// Live `http://` or `https://` URL loaded directly in `WKWebView`.
    Url(String),
    /// Single local HTML file served over a loopback HTTP server.
    LocalHtmlFile(String),
    /// Local directory containing `index.html` and static assets served over loopback HTTP.
    LocalHtmlDirectory(String),
    /// Local Rust → WASM module bundle directory served with hot-reload over loopback HTTP.
    WasmModuleDirectory(String),
}

/// A reviewable output produced by a coding agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    /// Unique identifier for this Artifact.
    pub id: ArtifactId,
    /// Display title shown in the Artifacts tab header.
    pub title: String,
    /// Backing URL, local HTML path, or WASM bundle directory to render.
    pub target: ArtifactTarget,
}

/// Current state of the workspace Keep Alive toggle and local power environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeepAliveState {
    /// True when the user has enabled the local macOS sleep assertion.
    pub enabled: bool,
    /// True when the local Mac is currently connected to AC wall power.
    pub on_ac_power: bool,
    /// True when at least one external display is attached (enabling macOS closed-lid clamshell mode).
    pub external_display_connected: bool,
}
