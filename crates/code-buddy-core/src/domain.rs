use std::fmt;

/// Unique identifier for a Host (`mbp`, `mini`, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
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
    /// The local MacBook Pro running direct native PTYs.
    Local,
    /// A remote SSH Host (such as `mini`) reached via `tmux -CC`.
    RemoteSsh { alias: String },
}

/// A machine capable of running coding agent terminals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub id: HostId,
    pub label: String,
    pub kind: HostKind,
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
    Running,
    NeedsAttention,
    Stopped,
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

/// A single persistent terminal process running on a Host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: SessionId,
    pub title: String,
    pub host_id: HostId,
    pub working_directory: Option<String>,
    pub status: SessionStatus,
    pub buddy_id: BuddyId,
    pub linked_ticket_id: Option<TicketId>,
    pub unread_attention: bool,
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
    Sidebar,
    BuddiesSliver,
    Terminal,
    Tickets,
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
    Tickets,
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
    pub id: PanelId,
    pub slot: PanelSlot,
    pub title: String,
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
    Mumbo,
    Crypto,
    LilCoach,
    Jumper,
    Shiney,
    MrMelts,
    Cake,
    Caky3,
    MiniCoach,
    Bronze,
    Silver,
    Gold,
    Diamond,
}

impl BuddySpecies {
    /// Default 8-pet rotation assigned to newly created Sessions.
    pub const DEFAULT_ROTATION: [Self; 8] = [
        Self::Mumbo,
        Self::Crypto,
        Self::LilCoach,
        Self::Jumper,
        Self::Shiney,
        Self::MrMelts,
        Self::Cake,
        Self::Caky3,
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
    pub id: BuddyId,
    pub session_id: SessionId,
    pub species: BuddySpecies,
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
    Frontier,
    Active,
    Blocked,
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
    pub id: TicketId,
    pub number: u64,
    pub repository: String,
    pub title: String,
    pub state: TicketState,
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
    Url(String),
    LocalHtmlFile(String),
    LocalHtmlDirectory(String),
    WasmModuleDirectory(String),
}

/// A reviewable output produced by a coding agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub id: ArtifactId,
    pub title: String,
    pub target: ArtifactTarget,
}

/// Current state of the workspace Keep Alive toggle and local power environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeepAliveState {
    pub enabled: bool,
    pub on_ac_power: bool,
    pub external_display_connected: bool,
}
